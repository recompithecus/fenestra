//! Copying, against a compositor that has given no window any focus.

use wayland_backend::{protocol::Argument, server::ObjectId as ServerObjectId};

use super::{test_compositor::Session, *};

const PRESS: u32 = 4210;
const TEXT: &str = "Old Town Square";

fn fixed(value: i32) -> i32 {
    value * 256
}

/// The source and the serial of the newest `set_selection` on `device`.
fn selection(session: &mut Session, device: &str) -> (ServerObjectId, u32) {
    session.request("a selection", |made| match made.arguments.as_slice() {
        [Argument::Object(source), Argument::Uint(serial)]
            if made.name == "set_selection" && made.object.interface().name == device =>
        {
            Some((source.clone(), *serial))
        }
        _ => None,
    })
}

/// Copies to both clipboards, and reads them as another client does.
fn assert_copies_with(session: &mut Session, press: u32) {
    let item = gpui::ClipboardItem::new_string(TEXT.to_owned());
    session.client.write_to_clipboard(item.clone());
    session.client.write_to_primary(item);
    for device in ["wl_data_device", "zwp_primary_selection_device_v1"] {
        let (source, serial) = selection(session, device);
        assert_eq!(serial, press, "{device}");
        let text = session.read_source(&source, "text/plain;charset=utf-8");
        assert_eq!(text, TEXT, "{device}");
    }
}

fn assert_no_focus(session: &Session) {
    let state = session.client.0.borrow();
    assert!(state.mouse_focused_window.is_none() && state.keyboard_focused_window.is_none());
}

#[test]
fn a_touch_is_a_press_for_both_clipboards_and_for_activation() {
    let mut session = Session::new(wl_seat::Capability::Touch);
    let (surface, surface_id) = session.create_surface();
    let touch = session.created_by("get_touch");
    session.send(
        &touch,
        "down",
        [
            Argument::Uint(PRESS),
            Argument::Uint(0),
            Argument::Object(surface_id),
            Argument::Int(0),
            Argument::Fixed(fixed(20)),
            Argument::Fixed(fixed(30)),
        ],
    );
    // The copy comes with the tap, so after the finger has left.
    let up = [
        Argument::Uint(PRESS + 1),
        Argument::Uint(80),
        Argument::Int(0),
    ];
    session.send(&touch, "up", up);
    let context = session.wait_for("the touch", |state| {
        state.serial_tracker.activation_context()
    });
    assert_eq!(context.serial.as_raw(), PRESS);
    assert_eq!(context.requesting_surface, surface);

    assert_no_focus(&session);
    assert_copies_with(&mut session, PRESS);
}

#[test]
fn a_press_counts_after_the_pointer_has_left() {
    let mut session = Session::new(wl_seat::Capability::Pointer);
    let (_surface, surface_id) = session.create_surface();
    let pointer = session.created_by("get_pointer");
    let enter = [
        Argument::Uint(PRESS - 1),
        Argument::Object(surface_id.clone()),
        Argument::Fixed(fixed(20)),
        Argument::Fixed(fixed(30)),
    ];
    session.send(&pointer, "enter", enter);
    const BTN_LEFT: u32 = 0x110;
    let pressed = wl_pointer::ButtonState::Pressed.into();
    let press = [PRESS, 0, BTN_LEFT, pressed].map(Argument::Uint);
    session.send(&pointer, "button", press);
    let leave = [Argument::Uint(PRESS + 1), Argument::Object(surface_id)];
    session.send(&pointer, "leave", leave);
    session.wait_for("the press", |state| state.serial_tracker.selection_serial());

    assert_no_focus(&session);
    assert_copies_with(&mut session, PRESS);
}

#[test]
fn nothing_is_asked_of_the_compositor_before_any_press() {
    let mut session = Session::new(wl_seat::Capability::Touch);
    let item = gpui::ClipboardItem::new_string(TEXT.to_owned());
    session.client.write_to_clipboard(item.clone());
    session.client.write_to_primary(item);
    // A request made after them has arrived, so theirs would have too.
    session.create_surface();
    assert_eq!(session.count("wl_data_device", "set_selection"), 0);
    assert_eq!(
        session.count("zwp_primary_selection_device_v1", "set_selection"),
        0
    );
}
