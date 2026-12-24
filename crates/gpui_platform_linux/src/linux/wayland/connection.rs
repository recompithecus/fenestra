//! The end of a Wayland connection, as the event loop learns of it.

use wayland_backend::client::WaylandError;
use wayland_client::{Connection, DispatchError, EventQueue};

/// Dispatches what the compositor sent, and fails once the compositor has
/// ended `connection` over a protocol error, so that the event loop ends.
///
/// calloop-wayland-source 0.4.1 reports a connection that was closed, but
/// drops a protocol error when it reads and when it flushes. The dead socket
/// stays readable, so the loop would turn for ever, with a whole core.
/// 0.4.2 reports both; this can go once every app's lock has it.
pub(crate) fn dispatch_pending<State>(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
) -> Result<usize, DispatchError> {
    let dispatched = queue.dispatch_pending(state)?;
    match connection.protocol_error() {
        Some(error) if dispatched == 0 => {
            Err(DispatchError::Backend(WaylandError::Protocol(error)))
        }
        _ => Ok(dispatched),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    use calloop::EventLoop;
    use calloop_wayland_source::WaylandSource;
    use wayland_client::{delegate_noop, protocol::wl_registry};

    use super::*;

    struct App;
    delegate_noop!(App: ignore wl_registry::WlRegistry);

    /// `wl_display.error` about object 2, the registry. libwayland takes only
    /// an error about another object than the display for a protocol error.
    fn protocol_error() -> Vec<u8> {
        let message = b"height 0\0\0\0\0";
        let size = 5 * 4 + message.len() as u32;
        let mut event = Vec::new();
        for word in [1, size << 16, 2, 1, 9] {
            event.extend_from_slice(&u32::to_ne_bytes(word));
        }
        event.extend_from_slice(message);
        event
    }

    /// Runs GPUI's loop on a connection whose compositor sends `last_words`
    /// and hangs up, and expects it to end.
    fn the_loop_ends_after(last_words: &[u8]) {
        let (client, mut compositor) = UnixStream::pair().unwrap();
        let connection = Connection::from_socket(client).unwrap();
        let queue = connection.new_event_queue::<App>();
        connection.display().get_registry(&queue.handle(), ());
        connection.flush().unwrap();
        let mut event_loop = EventLoop::<App>::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(WaylandSource::new(connection.clone(), queue), {
                move |_, queue, app| dispatch_pending(&connection, queue, app)
            })
            .unwrap();

        // With a request unread, the end of the socket would be a reset, and
        // that error does end the loop.
        compositor.read(&mut [0; 64]).unwrap();
        compositor.write_all(last_words).unwrap();
        drop(compositor);

        let mut turns = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            turns += 1;
            let turn = event_loop.dispatch(Some(Duration::from_millis(100)), &mut App);
            if turn.is_err() {
                return;
            }
        }
        panic!("the loop still turns on a dead connection, after {turns} turns");
    }

    #[test]
    fn a_protocol_error_ends_the_loop() {
        the_loop_ends_after(&protocol_error());
    }

    #[test]
    fn a_compositor_that_hangs_up_ends_the_loop() {
        the_loop_ends_after(&[]);
    }
}
