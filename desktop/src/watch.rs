//! Tells when the system clipboard changes, without reading its contents.

#[cfg(target_os = "macos")]
pub struct Watcher;

#[cfg(target_os = "macos")]
impl Watcher {
    pub fn new() -> Self {
        Self
    }

    /// A number that changes with the clipboard, or `None` if we can only poll.
    pub fn count(&self) -> Option<u64> {
        Some(objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() as u64)
    }

    /// Whether the source app (a password manager) marked the contents as secret.
    pub fn is_sensitive(&self) -> bool {
        objc2_app_kit::NSPasteboard::generalPasteboard()
            .types()
            .is_some_and(|types| types.iter().any(|t| t.to_string() == "org.nspasteboard.ConcealedType"))
    }
}

#[cfg(target_os = "windows")]
pub struct Watcher {
    markers: [u32; 2],
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
    fn RegisterClipboardFormatW(name: *const u16) -> u32;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
}

#[cfg(target_os = "windows")]
impl Watcher {
    pub fn new() -> Self {
        let register = |name: &str| {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
        };
        Self {
            markers: [
                register("ExcludeClipboardContentFromMonitorProcessing"),
                register("Clipboard Viewer Ignore"),
            ],
        }
    }

    pub fn count(&self) -> Option<u64> {
        // 0 means this window station gives no access to the counter.
        match unsafe { GetClipboardSequenceNumber() } {
            0 => None,
            n => Some(n.into()),
        }
    }

    pub fn is_sensitive(&self) -> bool {
        self.markers
            .iter()
            .any(|&m| m != 0 && unsafe { IsClipboardFormatAvailable(m) } != 0)
    }
}

#[cfg(target_os = "linux")]
pub use linux::Watcher;

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;

    /// Set by KeePassXC, Bitwarden, KWallet and others.
    const SENSITIVE_TYPE: &str = "x-kde-passwordManagerHint";

    #[derive(Default)]
    struct Shared {
        count: AtomicU64,
        sensitive: AtomicBool,
        alive: AtomicBool,
    }

    pub struct Watcher {
        shared: Arc<Shared>,
        wayland: bool,
    }

    impl Watcher {
        pub fn new() -> Self {
            let shared = Arc::new(Shared::default());
            let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
            // Same order as arboard, so we watch the clipboard that it reads.
            let wayland = on_wayland && (ext::start(&shared) || wlr::start(&shared));
            if !wayland && let Err(e) = x11::start(&shared) {
                eprintln!("[ClipSync] No clipboard change events ({e}); polling instead");
            }
            Self { shared, wayland }
        }

        pub fn count(&self) -> Option<u64> {
            self.shared
                .alive
                .load(Ordering::Acquire)
                .then(|| self.shared.count.load(Ordering::Acquire))
        }

        pub fn is_sensitive(&self) -> bool {
            if self.wayland {
                self.shared.sensitive.load(Ordering::Acquire)
            } else {
                x11::has_target(SENSITIVE_TYPE).unwrap_or(false)
            }
        }
    }

    impl Shared {
        /// Runs `body` on its own thread; when it ends, the clipboard is polled again.
        fn watch(self: &Arc<Self>, body: impl FnOnce(&Shared) + Send + 'static) {
            self.alive.store(true, Ordering::Release);
            let shared = Arc::clone(self);
            thread::spawn(move || {
                body(&shared);
                eprintln!("[ClipSync] Lost clipboard change events; polling instead");
                shared.alive.store(false, Ordering::Release);
            });
        }
    }

    mod x11 {
        use super::Shared;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        use x11rb::connection::Connection;
        use x11rb::protocol::Event;
        use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass};
        use x11rb::rust_connection::RustConnection;
        use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

        type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

        fn connect() -> Result<(RustConnection, u32)> {
            let (conn, screen) = x11rb::connect(None)?;
            let root = conn.setup().roots[screen].root;
            let win = conn.generate_id()?;
            conn.create_window(
                COPY_DEPTH_FROM_PARENT,
                win,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )?;
            Ok((conn, win))
        }

        fn atom(conn: &RustConnection, name: &str) -> Result<u32> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        }

        pub fn start(shared: &Arc<Shared>) -> Result<()> {
            let (conn, win) = connect()?;
            conn.xfixes_query_version(5, 0)?.reply()?;
            let clipboard = atom(&conn, "CLIPBOARD")?;
            conn.xfixes_select_selection_input(win, clipboard, SelectionEventMask::SET_SELECTION_OWNER)?
                .check()?;
            shared.watch(move |s| {
                while let Ok(ev) = conn.wait_for_event() {
                    if let Event::XfixesSelectionNotify(_) = ev {
                        s.count.fetch_add(1, Ordering::AcqRel);
                    }
                }
            });
            Ok(())
        }

        /// Asks the clipboard owner whether it offers the given type.
        pub fn has_target(name: &str) -> Result<bool> {
            let (conn, win) = connect()?;
            let (clipboard, targets) = (atom(&conn, "CLIPBOARD")?, atom(&conn, "TARGETS")?);
            let (wanted, prop) = (atom(&conn, name)?, atom(&conn, "CLIPSYNC_TARGETS")?);
            conn.convert_selection(win, clipboard, targets, prop, CURRENT_TIME)?;
            conn.flush()?;
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                if let Some(Event::SelectionNotify(ev)) = conn.poll_for_event()? {
                    if ev.property == x11rb::NONE {
                        return Ok(false);
                    }
                    let reply = conn
                        .get_property(false, win, prop, AtomEnum::ATOM, 0, 4096)?
                        .reply()?;
                    return Ok(reply.value32().is_some_and(|mut v| v.any(|a| a == wanted)));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(false)
        }
    }

    /// The two data-control protocols differ only in the names of their types.
    macro_rules! data_control {
        ($name:ident, $path:path, $manager:ident :: $manager_mod:ident,
         $device:ident :: $device_mod:ident, $offer:ident :: $offer_mod:ident) => {
            mod $name {
                use super::{SENSITIVE_TYPE, Shared};
                use std::sync::Arc;
                use std::sync::atomic::Ordering;
                use wayland_client::globals::{GlobalListContents, registry_queue_init};
                use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
                use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child};
                use $path::{
                    $device_mod::{self, $device},
                    $manager_mod::$manager,
                    $offer_mod::{self, $offer},
                };

                #[derive(Default)]
                struct Watch {
                    /// Offers announced but not yet replaced, and whether each is secret.
                    offers: Vec<($offer, bool)>,
                    current: Option<$offer>,
                    count: u64,
                    sensitive: bool,
                    finished: bool,
                }

                pub fn start(shared: &Arc<Shared>) -> bool {
                    connect(shared).is_some()
                }

                fn connect(shared: &Arc<Shared>) -> Option<()> {
                    let conn = Connection::connect_to_env().ok()?;
                    let (globals, mut queue) = registry_queue_init::<Watch>(&conn).ok()?;
                    let qh = queue.handle();
                    let manager: $manager = globals.bind(&qh, 1..=1, ()).ok()?;
                    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).ok()?;
                    let device = manager.get_data_device(&seat, &qh, ());
                    let mut watch = Watch::default();
                    queue.roundtrip(&mut watch).ok()?;
                    shared.watch(move |s| {
                        let _keep = (conn, device);
                        while !watch.finished {
                            s.sensitive.store(watch.sensitive, Ordering::Release);
                            s.count.store(watch.count, Ordering::Release);
                            if queue.blocking_dispatch(&mut watch).is_err() {
                                break;
                            }
                        }
                    });
                    Some(())
                }

                impl Dispatch<$device, ()> for Watch {
                    fn event(
                        w: &mut Self,
                        _: &$device,
                        event: $device_mod::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                        match event {
                            $device_mod::Event::DataOffer { id } => w.offers.push((id, false)),
                            $device_mod::Event::Selection { id } => {
                                w.sensitive = w.offers.iter().any(|(o, secret)| Some(o) == id.as_ref() && *secret);
                                w.count += 1;
                                if let Some(old) = std::mem::replace(&mut w.current, id) {
                                    w.offers.retain(|(o, _)| *o != old);
                                    old.destroy();
                                }
                            }
                            $device_mod::Event::Finished => w.finished = true,
                            _ => {}
                        }
                    }

                    event_created_child!(Watch, $device, [
                        $device_mod::EVT_DATA_OFFER_OPCODE => ($offer, ()),
                    ]);
                }

                impl Dispatch<$offer, ()> for Watch {
                    fn event(
                        w: &mut Self,
                        offer: &$offer,
                        event: $offer_mod::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                        if let $offer_mod::Event::Offer { mime_type } = event
                            && mime_type == SENSITIVE_TYPE
                            && let Some(o) = w.offers.iter_mut().find(|(o, _)| o == offer)
                        {
                            o.1 = true;
                        }
                    }
                }

                impl Dispatch<WlRegistry, GlobalListContents> for Watch {
                    fn event(
                        _: &mut Self,
                        _: &WlRegistry,
                        _: <WlRegistry as Proxy>::Event,
                        _: &GlobalListContents,
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }

                delegate_noop!(Watch: ignore WlSeat);
                delegate_noop!(Watch: ignore $manager);
            }
        };
    }

    data_control!(
        ext,
        wayland_protocols::ext::data_control::v1::client,
        ExtDataControlManagerV1::ext_data_control_manager_v1,
        ExtDataControlDeviceV1::ext_data_control_device_v1,
        ExtDataControlOfferV1::ext_data_control_offer_v1
    );
    data_control!(
        wlr,
        wayland_protocols_wlr::data_control::v1::client,
        ZwlrDataControlManagerV1::zwlr_data_control_manager_v1,
        ZwlrDataControlDeviceV1::zwlr_data_control_device_v1,
        ZwlrDataControlOfferV1::zwlr_data_control_offer_v1
    );
}
