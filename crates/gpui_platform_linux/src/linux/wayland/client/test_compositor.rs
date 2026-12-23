//! A compositor inside the test process. It has no screen and no rules of its
//! own: a test sends the client any event in any order, and sees each request
//! that the client makes.

use std::{
    any::Any,
    ffi::CString,
    os::fd::OwnedFd,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

use calloop::EventLoop;
use wayland_backend::{
    protocol::{Argument, Message},
    server::{
        Backend, ClientData, ClientId, GlobalHandler, GlobalId, Handle, ObjectData, ObjectId,
    },
};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;

use super::*;

/// How long a test waits for something that must happen before it fails.
const PATIENCE: Duration = Duration::from_secs(10);

/// One request of the client.
pub(super) struct Request {
    pub(super) object: ObjectId,
    pub(super) name: &'static str,
    pub(super) arguments: Vec<Argument<ObjectId, OwnedFd>>,
}

type Requests = Arc<Mutex<Vec<Request>>>;

struct Client;

impl ClientData for Client {}

struct Recorder;

impl ObjectData<Requests> for Recorder {
    fn request(
        self: Arc<Self>,
        _: &Handle,
        requests: &mut Requests,
        _: ClientId,
        message: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData<Requests>>> {
        let creates_object = message
            .args
            .iter()
            .any(|argument| matches!(argument, Argument::NewId(_)));
        requests.lock().unwrap().push(Request {
            name: message.sender_id.interface().requests[usize::from(message.opcode)].name,
            object: message.sender_id,
            arguments: message.args.into_iter().collect(),
        });
        creates_object.then_some(self as Arc<dyn ObjectData<Requests>>)
    }

    fn destroyed(self: Arc<Self>, _: &Handle, _: &mut Requests, _: ClientId, _: ObjectId) {}
}

struct Global {
    seat_capabilities: wl_seat::Capability,
}

impl GlobalHandler<Requests> for Global {
    fn bind(
        self: Arc<Self>,
        handle: &Handle,
        _: &mut Requests,
        _: ClientId,
        _: GlobalId,
        object: ObjectId,
    ) -> Arc<dyn ObjectData<Requests>> {
        if object.interface().name == wl_seat::WlSeat::interface().name {
            let capabilities = Argument::Uint(self.seat_capabilities.bits());
            send(handle, &object, "capabilities", [capabilities]);
        }
        Arc::new(Recorder)
    }
}

fn send(
    handle: &Handle,
    object: &ObjectId,
    event: &str,
    arguments: impl IntoIterator<Item = Argument<ObjectId, RawFd>>,
) {
    let interface = object.interface();
    let opcode = interface
        .events
        .iter()
        .position(|description| description.name == event)
        .unwrap_or_else(|| panic!("{interface} has no event {event}"));
    handle
        .send_event(Message {
            sender_id: object.clone(),
            opcode: opcode as u16,
            args: arguments.into_iter().collect(),
        })
        .expect("the object is alive");
}

/// A client connected to a compositor of its own.
pub(super) struct Session {
    pub(super) client: WaylandConnection,
    event_loop: EventLoop<'static, ()>,
    handle: Handle,
    requests: Requests,
    finished: Arc<AtomicBool>,
    compositor: Option<JoinHandle<()>>,
    _receivers: Box<dyn Any>,
}

impl Session {
    /// Connects a client to a seat that has only `seat_capabilities`.
    pub(super) fn new(seat_capabilities: wl_seat::Capability) -> Self {
        let mut backend = Backend::<Requests>::new().expect("start the compositor");
        let mut handle = backend.handle();
        for (interface, version) in [
            (wl_compositor::WlCompositor::interface(), 4),
            (wl_shm::WlShm::interface(), 1),
            (wl_seat::WlSeat::interface(), 5),
            (xdg_wm_base::XdgWmBase::interface(), 1),
            (
                wl_data_device_manager::WlDataDeviceManager::interface(),
                WL_DATA_DEVICE_MANAGER_VERSION,
            ),
            (ZwpPrimarySelectionDeviceManagerV1::interface(), 1),
        ] {
            handle.create_global::<Requests>(
                interface,
                version,
                Arc::new(Global { seat_capabilities }),
            );
        }
        let (compositor_end, client_end) = UnixStream::pair().expect("create a socket pair");
        handle
            .insert_client(compositor_end, Arc::new(Client))
            .expect("accept the client");

        let requests = Requests::default();
        let finished = Arc::new(AtomicBool::new(false));
        // Attaching blocks until the compositor has answered, so it needs a
        // thread of its own.
        let compositor = std::thread::spawn({
            let (mut requests, finished) = (requests.clone(), finished.clone());
            move || {
                while !finished.load(Ordering::Relaxed) {
                    backend.dispatch_all_clients(&mut requests).ok();
                    backend.flush(None).ok();
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });

        let event_loop = EventLoop::try_new().expect("create an event loop");
        let (common, main_receiver, power_receiver) = LinuxCommon::new(event_loop.get_signal());
        let client = WaylandConnection::attach(
            event_loop.handle(),
            Rc::new(RefCell::new(common)),
            &GraphicalEnvironment::default(),
            Some(client_end),
            None,
        )
        .expect("connect to the compositor");

        Self {
            client,
            event_loop,
            handle,
            requests,
            finished,
            compositor: Some(compositor),
            _receivers: Box::new((main_receiver, power_receiver)),
        }
    }

    /// Sends `event` to an object of the client.
    pub(super) fn send(
        &mut self,
        object: &ObjectId,
        event: &str,
        arguments: impl IntoIterator<Item = Argument<ObjectId, RawFd>>,
    ) {
        send(&self.handle, object, event, arguments);
        self.handle.flush(None).expect("flush the event");
    }

    /// Runs the client until `found` answers. Fails when that takes too long.
    pub(super) fn wait_for<T>(
        &mut self,
        what: &str,
        mut found: impl FnMut(&WaylandClientState) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(answer) = found(&self.client.0.borrow()) {
                return answer;
            }
            assert!(Instant::now() < deadline, "waited in vain for {what}");
            self.event_loop
                .dispatch(Duration::from_millis(5), &mut ())
                .expect("run the client");
        }
    }

    /// Waits for the newest request that `find` accepts.
    pub(super) fn request<T>(&mut self, what: &str, find: impl Fn(&Request) -> Option<T>) -> T {
        let requests = self.requests.clone();
        self.wait_for(what, |_| {
            requests.lock().unwrap().iter().rev().find_map(&find)
        })
    }

    /// The object that the client's newest `request` created.
    pub(super) fn created_by(&mut self, request: &str) -> ObjectId {
        self.request(request, |made| {
            made.arguments.iter().find_map(|argument| match argument {
                Argument::NewId(id) if made.name == request => Some(id.clone()),
                _ => None,
            })
        })
    }

    /// How often the client has made `request` on an `interface`.
    pub(super) fn count(&self, interface: &str, request: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|made| made.object.interface().name == interface && made.name == request)
            .count()
    }

    /// A new surface, as the client and as the compositor know it.
    pub(super) fn create_surface(&mut self) -> (wl_surface::WlSurface, ObjectId) {
        let surface = {
            let state = self.client.0.borrow();
            let Globals { compositor, qh, .. } = &state.globals;
            compositor.create_surface(qh, ())
        };
        let number = surface.id().protocol_id();
        let id = self.request("the surface", |made| match made.arguments.as_slice() {
            [Argument::NewId(id)] if made.name == "create_surface" => {
                (id.protocol_id() == number).then(|| id.clone())
            }
            _ => None,
        });
        (surface, id)
    }

    /// Reads what `source` gives another client that asks for `mime_type`.
    pub(super) fn read_source(&mut self, source: &ObjectId, mime_type: &str) -> String {
        let pipe = Pipe::new().expect("create a pipe");
        let mime_type = CString::new(mime_type).expect("a mime type has no NUL");
        self.send(
            source,
            "send",
            [
                Argument::Str(Some(Box::new(mime_type))),
                Argument::Fd(pipe.write.as_raw_fd()),
            ],
        );
        drop(pipe.write);
        let reader = std::thread::spawn(move || std::io::read_to_string(pipe.read));
        self.wait_for("the text", |_| reader.is_finished().then_some(()));
        reader.join().unwrap().expect("read the text")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Relaxed);
        if let Some(compositor) = self.compositor.take() {
            compositor.join().ok();
        }
    }
}
