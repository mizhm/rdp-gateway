use ironrdp_input::{MouseButton, MousePosition, Operation, Scancode, WheelRotations};

use super::protocol::ClientMsg;

/// `None` for messages that are not input (frame acknowledgements).
pub fn to_operation(msg: ClientMsg) -> Option<Operation> {
    let op = match msg {
        ClientMsg::Move { x, y } => Operation::MouseMove(MousePosition { x, y }),
        ClientMsg::Button { button, down } => {
            let b = match button {
                1 => MouseButton::Middle,
                2 => MouseButton::Right,
                3 => MouseButton::X1,
                4 => MouseButton::X2,
                _ => MouseButton::Left,
            };
            if down {
                Operation::MouseButtonPressed(b)
            } else {
                Operation::MouseButtonReleased(b)
            }
        }
        ClientMsg::Wheel { vertical, units } => Operation::WheelRotations(WheelRotations {
            is_vertical: vertical,
            rotation_units: units,
        }),
        ClientMsg::Key { scancode, down } => {
            let sc = Scancode::from_u16(scancode);
            if down {
                Operation::KeyPressed(sc)
            } else {
                Operation::KeyReleased(sc)
            }
        }
        ClientMsg::FrameDecoded { .. } | ClientMsg::Focus { .. } => return None,
    };
    Some(op)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Operation has no PartialEq; its Debug output is a faithful stand-in.
    macro_rules! assert_op {
        ($got:expr, $want:expr) => {
            assert_eq!(format!("{:?}", $got), format!("{:?}", $want))
        };
    }

    #[test]
    fn move_maps() {
        assert_op!(
            to_operation(ClientMsg::Move { x: 5, y: 6 }),
            Some(Operation::MouseMove(MousePosition { x: 5, y: 6 }))
        );
    }

    #[test]
    fn buttons_map() {
        let expected = [
            MouseButton::Left,
            MouseButton::Middle,
            MouseButton::Right,
            MouseButton::X1,
            MouseButton::X2,
        ];
        for (i, b) in expected.into_iter().enumerate() {
            assert_op!(
                to_operation(ClientMsg::Button {
                    button: i as u8,
                    down: true
                }),
                Some(Operation::MouseButtonPressed(b))
            );
            assert_op!(
                to_operation(ClientMsg::Button {
                    button: i as u8,
                    down: false
                }),
                Some(Operation::MouseButtonReleased(b))
            );
        }
    }

    #[test]
    fn wheel_maps() {
        assert_op!(
            to_operation(ClientMsg::Wheel {
                vertical: false,
                units: -120
            }),
            Some(Operation::WheelRotations(WheelRotations {
                is_vertical: false,
                rotation_units: -120
            }))
        );
    }

    #[test]
    fn key_maps_extended() {
        assert_op!(
            to_operation(ClientMsg::Key {
                scancode: 0xE04B,
                down: true
            }),
            Some(Operation::KeyPressed(Scancode::from_u16(0xE04B)))
        );
        assert_op!(
            to_operation(ClientMsg::Key {
                scancode: 0x1E,
                down: false
            }),
            Some(Operation::KeyReleased(Scancode::from_u16(0x1E)))
        );
    }

    #[test]
    fn frame_decoded_is_not_input() {
        assert!(to_operation(ClientMsg::FrameDecoded { frame_id: 1 }).is_none());
    }
}
