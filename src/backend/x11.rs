//! X11 output enumeration through RandR, matching linux-wallpaperengine's X11
//! driver: it renders every output whose connection is `Connected` and that has
//! an active CRTC, named by its RandR output name, into one root-sized pixmap.
//! The renderer reads RandR once at start, so the CRTC and root size are part of
//! each output's lifetime.
use super::{Output, OutputLifetime, X11Area};
use anyhow::{Context, Result};
use std::{
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    errors::ReplyError,
    protocol::{
        randr::{self, ConnectionExt as _},
        res::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _},
    },
    rust_connection::RustConnection,
};

/// Longest wait for the surviving renderer to paint once the replacement is gone.
const RESTORE_TIMEOUT: Duration = Duration::from_secs(2);

/// The renderer picks its X11 driver from `XDG_SESSION_TYPE`; so do we, so the
/// connector names we list are the ones it resolves.
pub fn session() -> bool {
    session_type(std::env::var_os("XDG_SESSION_TYPE").as_deref())
}

fn session_type(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|value| value == "x11")
}

/// The local socket of `DISPLAY` (`:1`, `:1.0`, `unix:1`), identifying this server instance.
fn socket_identity() -> Option<(u64, u64)> {
    let path = socket_path(&std::env::var("DISPLAY").ok()?)?;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

fn socket_path(display: &str) -> Option<String> {
    let (host, rest) = display.rsplit_once(':')?;
    if !(host.is_empty() || host == "unix") {
        return None;
    }
    let number = rest.split('.').next()?;
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("/tmp/.X11-unix/X{number}"))
}

/// Treats an X11 error for one output (it disappeared mid-query) as absence.
fn optional<T>(reply: std::result::Result<T, ReplyError>) -> Result<Option<T>> {
    match reply {
        Ok(value) => Ok(Some(value)),
        Err(ReplyError::X11Error(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn connect() -> Result<(RustConnection, xproto::Window)> {
    let (conn, screen) = x11rb::connect(None).context("connect to the X server")?;
    let root = conn.setup().roots[screen].root;
    let version = conn.randr_query_version(1, 3)?.reply()?;
    anyhow::ensure!(
        (version.major_version, version.minor_version) >= (1, 3),
        "The X server lacks RandR 1.3."
    );
    Ok((conn, root))
}

/// One RandR output as the server reports it.
#[derive(Debug)]
pub(crate) struct RawOutput {
    pub id: u32,
    pub name: String,
    /// Xorg keeps an unplugged output's CRTC until something reconfigures it.
    pub connected: bool,
    /// The CRTC rectangle, when the output drives one.
    pub rect: Option<[i32; 4]>,
    pub edid: Option<Vec<u8>>,
}

/// Reads the outputs, or None when the configuration changed mid-query.
fn snapshot(conn: &RustConnection, root: xproto::Window) -> Result<Option<Vec<RawOutput>>> {
    // GetScreenResourcesCurrent reports the server's state without re-probing
    // the hardware, so polling it each second is cheap.
    let resources = conn.randr_get_screen_resources_current(root)?.reply()?;
    let edid = conn.intern_atom(true, b"EDID")?.reply()?.atom;
    let stale = |status| status == randr::SetConfig::INVALID_CONFIG_TIME;
    let mut outputs = Vec::new();
    for &id in &resources.outputs {
        let Some(info) = optional(
            conn.randr_get_output_info(id, resources.config_timestamp)?
                .reply(),
        )?
        else {
            continue;
        };
        if stale(info.status) {
            return Ok(None);
        }
        let connected = info.connection == randr::Connection::CONNECTED;
        if !connected {
            outputs.push(RawOutput {
                id,
                name: String::from_utf8_lossy(&info.name).into_owned(),
                connected,
                rect: None,
                edid: None,
            });
            continue;
        }
        let mut rect = None;
        if info.crtc != 0
            && let Some(crtc) = optional(
                conn.randr_get_crtc_info(info.crtc, resources.config_timestamp)?
                    .reply(),
            )?
        {
            if stale(crtc.status) {
                return Ok(None);
            }
            rect = (crtc.width > 0 && crtc.height > 0).then_some([
                i32::from(crtc.x),
                i32::from(crtc.y),
                i32::from(crtc.width),
                i32::from(crtc.height),
            ]);
        }
        let edid = if edid == u32::from(xproto::AtomEnum::NONE) {
            None
        } else {
            optional(
                conn.randr_get_output_property(
                    id,
                    edid,
                    xproto::AtomEnum::ANY,
                    0,
                    64,
                    false,
                    false,
                )?
                .reply(),
            )?
            .map(|property| property.data)
        };
        outputs.push(RawOutput {
            id,
            name: String::from_utf8_lossy(&info.name).into_owned(),
            connected,
            rect,
            edid,
        });
    }
    Ok(Some(outputs))
}

/// The outputs the renderer draws: connected with an active CRTC. Connected
/// outputs without one still count when deciding whether an identity is unique,
/// so switching between two identical displays cannot hand one the other's.
pub(crate) fn outputs_from(
    raw: Vec<RawOutput>,
    root: [u32; 2],
    socket: Option<(u64, u64)>,
) -> Vec<Output> {
    let mut outputs: Vec<_> = raw
        .into_iter()
        .filter(|raw| raw.connected)
        .map(|raw| {
            let (make, model, serial) =
                raw.edid.as_deref().and_then(parse_edid).unwrap_or_default();
            let [_, _, width, height] = raw.rect.unwrap_or_default();
            Output {
                name: raw.name,
                identity: None,
                make,
                model,
                serial,
                width,
                height,
                lifetime: socket.zip(raw.rect).map(|(socket, rect)| OutputLifetime {
                    socket,
                    global: raw.id,
                    x11: Some(X11Area { rect, root }),
                }),
            }
        })
        .collect();
    super::assign_identities(&mut outputs);
    outputs.retain(|output| output.width > 0);
    outputs
}

pub fn discover() -> Result<Vec<Output>> {
    let before = socket_identity();
    let (conn, root) = connect()?;
    for _ in 0..5 {
        let geometry = conn.get_geometry(root)?.reply()?;
        let root_size = [u32::from(geometry.width), u32::from(geometry.height)];
        if let Some(raw) = snapshot(&conn, root)? {
            // A server restarted on the same display number during the query
            // must not lend its outputs the old server's identity.
            let socket = before.filter(|before| Some(*before) == socket_identity());
            return Ok(outputs_from(raw, root_size, socket));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    anyhow::bail!("The X11 display configuration kept changing.")
}

/// Make (the EDID's PNP vendor ID), model and serial. Model and serial follow
/// libdisplay-info: the name and serial strings, else the product code and the
/// nonzero serial number in hex.
pub(crate) fn parse_edid(edid: &[u8]) -> Option<(String, String, String)> {
    const HEADER: [u8; 8] = [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];
    if edid.len() < 128 || edid[..8] != HEADER {
        return None;
    }
    let vendor = u16::from_be_bytes([edid[8], edid[9]]);
    let id: String = [10, 5, 0]
        .into_iter()
        .map(|shift| char::from(b'@' + ((vendor >> shift) & 0x1f) as u8))
        .collect();
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    let number = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);
    let descriptor = |tag: u8| {
        edid[54..126].as_chunks::<18>().0.iter().find_map(|d| {
            (d[..3] == [0, 0, 0] && d[3] == tag).then(|| {
                let text = &d[5..];
                let end = text.iter().position(|&b| b == b'\n').unwrap_or(text.len());
                String::from_utf8_lossy(&text[..end]).trim_end().to_owned()
            })
        })
    };
    let model = descriptor(0xfc)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("0x{product:04X}"));
    let serial = descriptor(0xff)
        .filter(|serial| !serial.is_empty())
        .or_else(|| (number != 0).then(|| format!("0x{number:08X}")))
        .unwrap_or_default();
    Some((id, model, serial))
}

/// The process ID and resource base of every local X client.
fn client_bases(conn: &RustConnection) -> Result<Vec<(u32, u32)>> {
    let spec = res::ClientIdSpec {
        client: 0,
        mask: res::ClientIdMask::LOCAL_CLIENT_PID,
    };
    Ok(conn
        .res_query_client_ids(&[spec])?
        .reply()?
        .ids
        .into_iter()
        .filter_map(|id| Some((id.value.first().copied()?, id.spec.client)))
        .collect())
}

fn root_property(conn: &RustConnection, root: xproto::Window) -> Result<Option<u32>> {
    let atom = conn.intern_atom(true, b"_XROOTPMAP_ID")?.reply()?.atom;
    if atom == u32::from(xproto::AtomEnum::NONE) {
        return Ok(None);
    }
    let reply = conn
        .get_property(false, root, atom, xproto::AtomEnum::PIXMAP, 0, 1)?
        .reply()?;
    Ok(reply.value32().and_then(|mut values| values.next()))
}

/// The pixmap a renderer last named in `_XROOTPMAP_ID`, read before a
/// replacement starts: a renderer paused behind a fullscreen window stops
/// rewriting the property, so it may never name the survivor's pixmap again.
pub fn root_background() -> Option<u32> {
    let (conn, root) = connect().ok()?;
    root_property(&conn, root).ok().flatten()
}

/// Points the root background back at the pixmap the `survivor` renderer paints.
///
/// The renderer sets the root background to its own pixmap when it starts, so
/// an `abandoned` replacement leaves the root on its dead pixmap while the
/// survivor keeps painting another. Waits for the abandoned renderer's X client
/// to leave, so none of its queued requests land afterwards, then accepts only a
/// `_XROOTPMAP_ID` pixmap that X-Resource shows the survivor owns: renderers
/// rewrite that property each frame, and pixmap IDs are reused across clients.
/// `before` is the property read before the replacement started, accepted on
/// the same ownership terms.
pub fn restore_root_background(survivor: u32, abandoned: u32, before: Option<u32>) -> Result<()> {
    let (conn, root) = connect()?;
    conn.res_query_version(1, 2)?.reply()?;
    let mask = conn.setup().resource_id_mask;
    let deadline = Instant::now() + RESTORE_TIMEOUT;
    loop {
        let clients = client_bases(&conn)?;
        let gone = !clients.iter().any(|(pid, _)| *pid == abandoned);
        let owned = |pixmap: &u32| {
            clients
                .iter()
                .any(|(pid, base)| *pid == survivor && pixmap & !mask == base & !mask)
        };
        let pixmap = root_property(&conn, root)?
            .filter(owned)
            .or(before.filter(owned));
        if gone && let Some(pixmap) = pixmap {
            conn.change_window_attributes(
                root,
                &xproto::ChangeWindowAttributesAux::new().background_pixmap(pixmap),
            )?
            .check()?;
            conn.clear_area(false, root, 0, 0, 0, 0)?.check()?;
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "The previous renderer has not painted since the replacement stopped."
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edid(vendor: &str, product: u16, serial: u32, descriptors: &[(u8, &str)]) -> Vec<u8> {
        let mut edid = vec![0u8; 128];
        edid[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        let letters: Vec<u16> = vendor.bytes().map(|b| u16::from(b - b'@')).collect();
        edid[8..10]
            .copy_from_slice(&(letters[0] << 10 | letters[1] << 5 | letters[2]).to_be_bytes());
        edid[10..12].copy_from_slice(&product.to_le_bytes());
        edid[12..16].copy_from_slice(&serial.to_le_bytes());
        for (slot, (tag, text)) in descriptors.iter().enumerate() {
            let d = &mut edid[54 + slot * 18..72 + slot * 18];
            d[3] = *tag;
            let mut bytes = text.as_bytes().to_vec();
            bytes.push(b'\n');
            bytes.resize(13, b' ');
            d[5..].copy_from_slice(&bytes);
        }
        edid
    }

    #[test]
    fn edid_follows_libdisplay_info_names() {
        let full = edid("DEL", 0xa0f3, 7, &[(0xfc, "DELL U2720Q"), (0xff, "ABC123")]);
        assert_eq!(
            parse_edid(&full),
            Some(("DEL".into(), "DELL U2720Q".into(), "ABC123".into()))
        );
        // No name or serial string: product code and numeric serial, as hex.
        let bare = edid("ACM", 0x12, 0x2a, &[]);
        assert_eq!(
            parse_edid(&bare),
            Some(("ACM".into(), "0x0012".into(), "0x0000002A".into()))
        );
        // No serial at all leaves the serial empty, so the output keys by connector.
        assert_eq!(parse_edid(&edid("ACM", 1, 0, &[])).unwrap().2, "");
        assert_eq!(parse_edid(&full[..100]), None);
        assert_eq!(parse_edid(&[0u8; 128]), None);
    }

    #[test]
    fn edid_identities_feed_the_shared_identity_rules() {
        let parsed = |serial| {
            let (make, model, serial) =
                parse_edid(&edid("ACM", 1, 0, &[(0xfc, "View"), (0xff, serial)])).unwrap();
            Output {
                name: "DP-1".into(),
                make,
                model,
                serial,
                ..Default::default()
            }
        };
        let mut outputs = [parsed("S1"), parsed("S2")];
        outputs[1].name = "DP-2".into();
        super::super::assign_identities(&mut outputs);
        assert_eq!(
            outputs[0].key(),
            super::super::OutputKey::Display("ACM View S1".into())
        );
        assert_eq!(outputs[0].label(), "View");
    }

    fn raw(id: u32, name: &str, rect: Option<[i32; 4]>, serial: &str) -> RawOutput {
        RawOutput {
            id,
            name: name.into(),
            connected: true,
            rect,
            edid: Some(edid("ACM", 1, 0, &[(0xfc, "View"), (0xff, serial)])),
        }
    }

    #[test]
    fn snapshots_list_what_the_renderer_draws() {
        let socket = Some((1, 2));
        let left = Some([0, 0, 1920, 1080]);
        let outputs = outputs_from(
            vec![
                raw(0x41, "DP-1", left, "S1"),
                raw(0x42, "DP-2", None, "S2"),
                RawOutput {
                    edid: None,
                    ..raw(0x43, "HDMI-1", Some([1920, 0, 1280, 1024]), "")
                },
                // Unplugged on Xorg: the renderer skips it although it keeps its CRTC.
                RawOutput {
                    connected: false,
                    ..raw(0x44, "HDMI-2", Some([3200, 0, 1280, 1024]), "S4")
                },
            ],
            [4480, 1080],
            socket,
        );
        let names: Vec<_> = outputs.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["DP-1", "HDMI-1"]);
        assert_eq!((outputs[0].width, outputs[0].height), (1920, 1080));
        assert_eq!(
            outputs[0].key(),
            super::super::OutputKey::Display("ACM View S1".into())
        );
        assert_eq!(
            outputs[1].key(),
            super::super::OutputKey::Connector("HDMI-1".into())
        );
        // Twin displays: the one without a CRTC still makes the identity ambiguous.
        let twins = outputs_from(
            vec![raw(0x41, "DP-1", left, "S1"), raw(0x42, "DP-2", None, "S1")],
            [1920, 1080],
            socket,
        );
        assert_eq!(twins.len(), 1);
        assert_eq!(
            twins[0].key(),
            super::super::OutputKey::Connector("DP-1".into())
        );
        // No local socket (a TCP DISPLAY): no lifetime, so Apply cannot confirm it.
        let remote = outputs_from(vec![raw(0x41, "DP-1", left, "S1")], [1920, 1080], None);
        assert_eq!(remote[0].lifetime, None);
    }

    #[test]
    fn x11_endpoints_end_when_the_renderer_view_changes() {
        let listed = |id, rect, root| {
            outputs_from(vec![raw(id, "DP-1", Some(rect), "S1")], root, Some((1, 2))).remove(0)
        };
        let shown = listed(0x41, [0, 0, 1920, 1080], [1920, 1080]);
        // Xorg keeps the output XID across a replug; the renderer's view is unchanged.
        assert!(shown.same_endpoint(&listed(0x41, [0, 0, 1920, 1080], [1920, 1080])));
        for changed in [
            listed(0x99, [0, 0, 1920, 1080], [1920, 1080]),
            listed(0x41, [1280, 0, 1920, 1080], [3200, 1080]),
            listed(0x41, [0, 0, 1920, 1080], [3200, 1080]),
            listed(0x41, [0, 0, 1280, 720], [1920, 1080]),
        ] {
            assert!(!shown.same_endpoint(&changed), "{changed:?}");
        }
        let mut other_server = listed(0x41, [0, 0, 1920, 1080], [1920, 1080]);
        other_server.lifetime.as_mut().unwrap().socket = (1, 3);
        assert!(!shown.same_endpoint(&other_server));
    }

    #[test]
    fn display_sockets_and_session_selection() {
        assert_eq!(socket_path(":1").as_deref(), Some("/tmp/.X11-unix/X1"));
        assert_eq!(
            socket_path("unix:12.0").as_deref(),
            Some("/tmp/.X11-unix/X12")
        );
        assert_eq!(socket_path("remote:0"), None);
        assert_eq!(socket_path(":"), None);
        assert!(session_type(Some("x11".as_ref())));
        assert!(!session_type(Some("wayland".as_ref())));
        assert!(!session_type(None));
    }
}
