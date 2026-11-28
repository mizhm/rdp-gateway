//! Messages exchanged with the browser over `/ws` (subprotocol `rdpgw.v1`), little-endian.

pub const SUBPROTOCOL: &str = "rdpgw.v1";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Login {
    pub user: String,
    pub pass: String,
    /// Client page version, logged to spot browsers running a stale cached app.js.
    #[serde(default)]
    pub build: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientMsg {
    Move {
        x: u16,
        y: u16,
    },
    Button {
        button: u8,
        down: bool,
    },
    Wheel {
        vertical: bool,
        units: i16,
    },
    Key {
        scancode: u16,
        down: bool,
    },
    FrameDecoded {
        frame_id: u32,
    },
    /// Diagnostic only: the page's window lost (false) or regained (true) focus.
    Focus {
        focused: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    AuthFailed,
    CertMismatch,
    TargetUnreachable,
    SessionEnded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMsg {
    Video {
        frame_id: u32,
        data: Vec<u8>,
    },
    DesktopSize {
        width: u16,
        height: u16,
    },
    Cursor {
        width: u16,
        height: u16,
        hotspot_x: u16,
        hotspot_y: u16,
        rgba: Vec<u8>,
    },
    CursorDefault,
    CursorHidden,
    Error {
        code: ErrorCode,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Binary(Vec<u8>),
    Text(String),
}

impl ClientMsg {
    /// Returns `None` for anything malformed; callers drop such messages.
    pub fn decode(b: &[u8]) -> Option<ClientMsg> {
        let u16_at = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?));
        let byte = |i: usize| b.get(i).copied();
        let flag = |i: usize| match byte(i)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        let msg = match *b.first()? {
            1 if b.len() == 5 => ClientMsg::Move {
                x: u16_at(1)?,
                y: u16_at(3)?,
            },
            2 if b.len() == 3 => {
                let button = byte(1).filter(|&v| v <= 4)?;
                ClientMsg::Button {
                    button,
                    down: flag(2)?,
                }
            }
            3 if b.len() == 4 => ClientMsg::Wheel {
                vertical: flag(1)?,
                units: u16_at(2)? as i16,
            },
            4 if b.len() == 4 => ClientMsg::Key {
                scancode: u16_at(1)?,
                down: flag(3)?,
            },
            6 if b.len() == 5 => ClientMsg::FrameDecoded {
                frame_id: u32::from_le_bytes(b[1..5].try_into().ok()?),
            },
            7 if b.len() == 2 => ClientMsg::Focus { focused: flag(1)? },
            _ => return None,
        };
        Some(msg)
    }
}

impl ServerMsg {
    pub fn encode(&self) -> Frame {
        let mut out = Vec::new();
        match self {
            ServerMsg::Video { frame_id, data } => {
                out.reserve(5 + data.len());
                out.push(1);
                out.extend(frame_id.to_le_bytes());
                out.extend(data);
            }
            ServerMsg::DesktopSize { width, height } => {
                out.push(2);
                out.extend(width.to_le_bytes());
                out.extend(height.to_le_bytes());
            }
            ServerMsg::Cursor {
                width,
                height,
                hotspot_x,
                hotspot_y,
                rgba,
            } => {
                out.push(3);
                for v in [width, height, hotspot_x, hotspot_y] {
                    out.extend(v.to_le_bytes());
                }
                out.extend(rgba);
            }
            ServerMsg::CursorDefault => out.push(4),
            ServerMsg::CursorHidden => out.push(5),
            ServerMsg::Error { code, detail } => {
                #[derive(serde::Serialize)]
                struct ErrorJson<'a> {
                    error: ErrorCode,
                    detail: &'a str,
                }
                let json = serde_json::to_string(&ErrorJson {
                    error: *code,
                    detail,
                })
                .unwrap_or_default();
                return Frame::Text(json);
            }
        }
        Frame::Binary(out)
    }
}

pub fn parse_login(text: &str) -> Option<Login> {
    serde_json::from_str::<Login>(text)
        .ok()
        .filter(|l| !l.user.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_each_client_msg() {
        assert_eq!(
            ClientMsg::decode(&[1, 0x10, 0, 0x20, 0]),
            Some(ClientMsg::Move { x: 16, y: 32 })
        );
        assert_eq!(
            ClientMsg::decode(&[2, 2, 1]),
            Some(ClientMsg::Button {
                button: 2,
                down: true
            })
        );
        assert_eq!(
            ClientMsg::decode(&[3, 1, 0x88, 0xFF]),
            Some(ClientMsg::Wheel {
                vertical: true,
                units: -120
            })
        );
        assert_eq!(
            ClientMsg::decode(&[4, 0x4B, 0xE0, 0]),
            Some(ClientMsg::Key {
                scancode: 0xE04B,
                down: false
            })
        );
        assert_eq!(
            ClientMsg::decode(&[6, 1, 0, 0, 0]),
            Some(ClientMsg::FrameDecoded { frame_id: 1 })
        );
        assert_eq!(
            ClientMsg::decode(&[7, 0]),
            Some(ClientMsg::Focus { focused: false })
        );
        assert_eq!(
            ClientMsg::decode(&[7, 1]),
            Some(ClientMsg::Focus { focused: true })
        );
    }

    #[test]
    fn decode_rejects_malformed() {
        for b in [
            &[][..],
            &[9],
            &[1, 0],
            &[6, 1, 0],
            &[2, 5, 1],
            &[3, 1, 0],
            &[4, 1, 0],
        ] {
            assert_eq!(ClientMsg::decode(b), None, "{b:?}");
        }
    }

    #[test]
    fn encode_video() {
        let m = ServerMsg::Video {
            frame_id: 7,
            data: vec![0, 0, 0, 1, 0x65],
        };
        assert_eq!(
            m.encode(),
            Frame::Binary(vec![1, 7, 0, 0, 0, 0, 0, 0, 1, 0x65])
        );
    }

    #[test]
    fn encode_desktop_size() {
        let m = ServerMsg::DesktopSize {
            width: 1920,
            height: 1080,
        };
        assert_eq!(m.encode(), Frame::Binary(vec![2, 0x80, 0x07, 0x38, 0x04]));
    }

    #[test]
    fn encode_cursor() {
        let m = ServerMsg::Cursor {
            width: 1,
            height: 2,
            hotspot_x: 3,
            hotspot_y: 4,
            rgba: vec![9; 8],
        };
        let mut want = vec![3, 1, 0, 2, 0, 3, 0, 4, 0];
        want.extend([9; 8]);
        assert_eq!(m.encode(), Frame::Binary(want));
    }

    #[test]
    fn encode_cursor_default_and_hidden() {
        assert_eq!(ServerMsg::CursorDefault.encode(), Frame::Binary(vec![4]));
        assert_eq!(ServerMsg::CursorHidden.encode(), Frame::Binary(vec![5]));
    }

    #[test]
    fn encode_error_is_json_text() {
        let m = ServerMsg::Error {
            code: ErrorCode::CertMismatch,
            detail: "x".into(),
        };
        assert_eq!(
            m.encode(),
            Frame::Text(r#"{"error":"cert_mismatch","detail":"x"}"#.into())
        );
    }

    #[test]
    fn parse_login_cases() {
        assert_eq!(
            parse_login(r#"{"user":"minh","pass":"pw"}"#),
            Some(Login {
                user: "minh".into(),
                pass: "pw".into(),
                build: String::new()
            })
        );
        assert_eq!(
            parse_login(r#"{"user":"minh","pass":"pw","build":"b1"}"#).map(|l| l.build),
            Some("b1".to_string())
        );
        for bad in [
            "{}",
            "nope",
            r#"{"user":"","pass":"x"}"#,
            r#"{"user":"minh"}"#,
        ] {
            assert_eq!(parse_login(bad), None, "{bad}");
        }
    }
}
