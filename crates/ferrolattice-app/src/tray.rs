//! Native tray controls. Only the aggregate unread count leaves the app.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Open,
    Dnd(bool),
    Quit,
}

pub(crate) use native::Tray;

const APP_NAME: &str = "Ferrolattice";
const ICON_SIDE: u16 = 32;

// Three columns by five rows. At 1x tray scale, a 2px bitmap cell remains 1px.
const GLYPHS: [[u8; 5]; 11] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
    [0b000, 0b010, 0b111, 0b010, 0b000],
];

/// The app icon at tray size (32 px, RGBA), decoded once.
fn base_icon() -> &'static [u8] {
    static BASE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let png = include_bytes!("../../../assets/icons/ferrolattice-32.png");
        match image::load_from_memory_with_format(png, image::ImageFormat::Png) {
            Ok(image) => image.into_rgba8().into_raw(),
            Err(_) => vec![0; usize::from(ICON_SIDE).pow(2) * 4],
        }
    })
}

fn icon_rgba(count: u32) -> Vec<u8> {
    use ferrolattice_theme::{DEFAULT_SCHEME_ID, Rgb, builtin_by_id};

    fn rgba(color: Rgb) -> [u8; 4] {
        [color.r, color.g, color.b, 255]
    }

    let palette = builtin_by_id(DEFAULT_SCHEME_ID).palette(false);
    let badge = rgba(palette.text_primary);
    let ink = rgba(palette.surface);
    let number = match count {
        0 => String::new(),
        1..=99 => count.to_string(),
        _ => "99+".to_owned(),
    };
    let digits: Vec<_> = number
        .bytes()
        .map(|b| match b {
            b'0'..=b'9' => &GLYPHS[usize::from(b - b'0')],
            _ => &GLYPHS[10],
        })
        .collect();
    let digit_width = u16::try_from(digits.len()).unwrap_or_default() * 8;
    let badge_left = ICON_SIDE - digit_width - 5;
    let mut image = base_icon().to_vec();

    if count > 0 {
        for y in 17..ICON_SIDE {
            for x in badge_left..ICON_SIDE {
                let mut pixel = badge;
                let glyph_x = x.saturating_sub(badge_left + 4);
                if x >= badge_left + 4
                    && (19..29).contains(&y)
                    && glyph_x % 8 < 6
                    && let Some(glyph) = digits.get(usize::from(glyph_x / 8))
                    && (glyph[usize::from((y - 19) / 2)] & (0b100 >> ((glyph_x % 8) / 2))) != 0
                {
                    pixel = ink;
                }
                let at = (usize::from(y) * usize::from(ICON_SIDE) + usize::from(x)) * 4;
                if let Some(target) = image.get_mut(at..at + 4) {
                    target.copy_from_slice(&pixel);
                }
            }
        }
    }
    image
}

#[cfg(windows)]
mod native {
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
        menu::{CheckMenuItem, Menu, MenuEvent, MenuItem},
    };

    use super::{APP_NAME, Action, ICON_SIDE, icon_rgba};

    pub(crate) struct Tray {
        icon: TrayIcon,
        open: MenuItem,
        dnd: CheckMenuItem,
        quit: MenuItem,
        unread: u32,
    }

    impl Tray {
        pub(crate) fn new(open: String, dnd: String, quit: String) -> Option<Self> {
            Self::build(open, dnd, quit)
                .inspect_err(|error| tracing::debug!(%error, "could not start the tray icon"))
                .ok()
        }

        fn build(open: String, dnd: String, quit: String) -> anyhow::Result<Self> {
            let menu = Menu::new();
            let open = MenuItem::new(open, true, None);
            let dnd = CheckMenuItem::new(dnd, true, false, None);
            let quit = MenuItem::new(quit, true, None);
            menu.append_items(&[&open, &dnd, &quit])?;
            let icon = TrayIconBuilder::new()
                .with_tooltip(APP_NAME)
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_icon(Self::icon(0)?)
                .build()?;
            Ok(Self {
                icon,
                open,
                dnd,
                quit,
                unread: 0,
            })
        }

        fn icon(count: u32) -> anyhow::Result<Icon> {
            let side = u32::from(ICON_SIDE);
            Ok(Icon::from_rgba(icon_rgba(count), side, side)?)
        }

        pub(crate) fn set_unread(&mut self, count: u32) {
            let count = count.min(100);
            if self.unread == count {
                return;
            }
            let result = Self::icon(count).and_then(|icon| {
                self.icon.set_icon(Some(icon))?;
                Ok(())
            });
            match result {
                Ok(()) => self.unread = count,
                Err(error) => tracing::trace!(%error, "could not update the tray icon"),
            }
        }

        pub(crate) fn set_labels(&mut self, open: String, dnd: String, quit: String) {
            if self.open.text() != open {
                self.open.set_text(open);
            }
            if self.dnd.text() != dnd {
                self.dnd.set_text(dnd);
            }
            if self.quit.text() != quit {
                self.quit.set_text(quit);
            }
        }

        pub(crate) fn poll(&mut self) -> Option<Action> {
            for event in MenuEvent::receiver().try_iter() {
                if event.id() == self.open.id() {
                    return Some(Action::Open);
                }
                if event.id() == self.dnd.id() {
                    return Some(Action::Dnd(self.dnd.is_checked()));
                }
                if event.id() == self.quit.id() {
                    return Some(Action::Quit);
                }
            }

            TrayIconEvent::receiver()
                .try_iter()
                .find_map(|event| match event {
                    TrayIconEvent::Click {
                        id,
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } if id == *self.icon.id() => Some(Action::Open),
                    _ => None,
                })
        }

        pub(crate) fn available(&self) -> bool {
            // The window behind the tray icon may exist before Explorer registers it.
            // Query the shell's icon rectangle to check actual registration.
            self.icon.rect().is_some()
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    use ksni::{
        TrayMethods as _,
        menu::{CheckmarkItem, MenuItem, StandardItem},
    };
    use tokio::sync::watch;

    use super::{APP_NAME, Action, ICON_SIDE, icon_rgba};

    const START_TIMEOUT: Duration = Duration::from_secs(1);

    pub(crate) struct Tray {
        actions: mpsc::Receiver<Action>,
        display: watch::Sender<Display>,
        available: Arc<AtomicBool>,
    }

    #[derive(Clone)]
    struct Display {
        open: String,
        dnd: String,
        quit: String,
        unread: u32,
    }

    struct Notifier {
        actions: mpsc::Sender<Action>,
        display: Display,
        dnd: bool,
        available: Arc<AtomicBool>,
    }

    impl Tray {
        pub(crate) fn new(open: String, dnd: String, quit: String) -> Option<Self> {
            let display = Display {
                open,
                dnd,
                quit,
                unread: 0,
            };
            let (display_tx, display_rx) = watch::channel(display.clone());
            let (action_tx, action_rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let available = Arc::new(AtomicBool::new(true));
            let notifier = Notifier {
                actions: action_tx,
                display,
                dnd: false,
                available: Arc::clone(&available),
            };
            thread::Builder::new()
                .name("ferrolattice-tray".into())
                .spawn(move || {
                    let runtime = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime,
                        Err(error) => {
                            tracing::debug!(%error, "could not start the tray runtime");
                            return;
                        }
                    };
                    runtime.block_on(notifier.run(display_rx, ready_tx));
                })
                .inspect_err(|error| tracing::debug!(%error, "could not start the tray thread"))
                .ok()?;
            // Wait only briefly. A hanging D-Bus host must not hold up the window.
            ready_rx.recv_timeout(START_TIMEOUT).ok()?;
            Some(Self {
                actions: action_rx,
                display: display_tx,
                available,
            })
        }

        pub(crate) fn set_unread(&mut self, count: u32) {
            let count = count.min(100);
            self.display.send_if_modified(|display| {
                if display.unread == count {
                    return false;
                }
                display.unread = count;
                true
            });
        }

        pub(crate) fn set_labels(&mut self, open: String, dnd: String, quit: String) {
            self.display.send_if_modified(|display| {
                if display.open == open && display.dnd == dnd && display.quit == quit {
                    return false;
                }
                display.open = open;
                display.dnd = dnd;
                display.quit = quit;
                true
            });
        }

        pub(crate) fn poll(&mut self) -> Option<Action> {
            self.actions.try_recv().ok()
        }

        pub(crate) fn available(&self) -> bool {
            !self.display.is_closed() && self.available.load(Ordering::Acquire)
        }
    }

    impl Notifier {
        async fn run(self, mut display: watch::Receiver<Display>, ready: mpsc::SyncSender<()>) {
            let sandboxed = std::path::Path::new("/.flatpak-info").is_file();
            let start = self.disable_dbus_name(sandboxed).spawn();
            let handle = match tokio::time::timeout(START_TIMEOUT, start).await {
                Ok(Ok(handle)) => handle,
                Ok(Err(error)) => {
                    tracing::debug!(%error, "no StatusNotifier tray available");
                    return;
                }
                Err(_) => return,
            };

            if ready.send(()).is_ok() {
                while display.changed().await.is_ok() {
                    let updated = display.borrow_and_update().clone();
                    if handle.update(|tray| tray.display = updated).await.is_none() {
                        break;
                    }
                }
            }
            handle.shutdown().await;
        }
    }

    impl ksni::Tray for Notifier {
        fn id(&self) -> String {
            APP_NAME.into()
        }

        fn title(&self) -> String {
            APP_NAME.into()
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.actions.send(Action::Open);
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let mut data = icon_rgba(self.display.unread);
            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            vec![ksni::Icon {
                width: i32::from(ICON_SIDE),
                height: i32::from(ICON_SIDE),
                data,
            }]
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                StandardItem {
                    label: self.display.open.clone(),
                    activate: Box::new(|tray: &mut Self| {
                        let _ = tray.actions.send(Action::Open);
                    }),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: self.display.dnd.clone(),
                    checked: self.dnd,
                    activate: Box::new(|tray: &mut Self| {
                        tray.dnd = !tray.dnd;
                        let _ = tray.actions.send(Action::Dnd(tray.dnd));
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: self.display.quit.clone(),
                    activate: Box::new(|tray: &mut Self| {
                        let _ = tray.actions.send(Action::Quit);
                    }),
                    ..Default::default()
                }
                .into(),
            ]
        }

        fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
            self.available.store(false, Ordering::Release);
            false
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod native {
    use super::Action;

    pub(crate) struct Tray;

    impl Tray {
        pub(crate) fn new(_open: String, _dnd: String, _quit: String) -> Option<Self> {
            None
        }

        pub(crate) fn set_unread(&mut self, _count: u32) {}
        pub(crate) fn set_labels(&mut self, _open: String, _dnd: String, _quit: String) {}
        pub(crate) fn poll(&mut self) -> Option<Action> {
            None
        }
        pub(crate) fn available(&self) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_badge_distinguishes_counts_and_caps_at_99_plus() {
        let empty = icon_rgba(0);
        let one = icon_rgba(1);
        assert_eq!(empty.len(), usize::from(ICON_SIDE).pow(2) * 4);
        assert_ne!(empty, one);
        assert_ne!(one, icon_rgba(2));
        assert_ne!(icon_rgba(99), icon_rgba(100));
        assert_eq!(icon_rgba(100), icon_rgba(u32::MAX));
    }
}
