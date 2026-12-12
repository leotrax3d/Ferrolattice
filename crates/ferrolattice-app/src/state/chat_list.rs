use std::{cmp::Reverse, collections::HashSet};

use ferrolattice_core::Command;
use slint::Model as _;

use super::{Ui, with};
use crate::{AppState, RoomRow};

#[derive(Default)]
pub(super) struct FilterSpec {
    mode: i32,
    pub(super) space_rooms: Option<HashSet<String>>,
    words: Vec<String>,
}

impl FilterSpec {
    fn passes(&self, room: &RoomRow, keep_read_room: bool) -> bool {
        let matches_chip = match self.mode {
            1 => room.unread > 0 || keep_read_room,
            2 => !room.direct,
            3 => room.direct,
            _ => true,
        };
        matches_chip
            && room.archived == (self.mode == 4)
            && self
                .space_rooms
                .as_ref()
                .is_none_or(|rooms| rooms.contains(room.id.as_str()))
            && crate::search::matches(&room.name, &self.words)
    }
}

fn sort_key(row: &RoomRow, timestamp: u64) -> Reverse<(bool, bool, u64)> {
    Reverse((row.pinned, row.unread > 0, timestamp))
}

pub(super) fn install_callbacks(app: &AppState<'_>) {
    app.on_filter_changed(|mode, query| {
        with(|ui| {
            ui.filter.mode = mode;
            ui.filter.words = crate::search::words(&query);
            ui.refresh_chat_list(false);
        });
    });
    app.on_cycle_chat(|backwards| {
        with(|ui| ui.cycle_chat(backwards));
    });
    app.on_open_first_chat(|| {
        with(|ui| {
            if let Some(row) = ui.visible_rooms.row_data(0) {
                ui.select_room(&row.id);
            }
        });
    });
    app.on_set_room_muted(|id, muted| {
        with(|ui| {
            ui.send(Command::SetMuted {
                room_id: id.to_string(),
                muted,
            });
        });
    });
    app.on_set_room_pinned(|id, pinned| {
        with(|ui| {
            ui.send(Command::SetPinned {
                room_id: id.to_string(),
                pinned,
            });
        });
    });
    app.on_set_room_archived(|id, archived| {
        with(|ui| {
            ui.send(Command::SetArchived {
                room_id: id.to_string(),
                archived,
            });
        });
    });
    app.on_set_room_unread(|id, unread| {
        with(|ui| {
            if ui.open_room.as_deref() == Some(id.as_str()) {
                ui.pause_auto_read = unread;
            }
            let room_id = id.to_string();
            ui.send(if unread {
                Command::SetUnread { room_id, unread }
            } else {
                Command::MarkAsRead { room_id }
            });
        });
    });
}

impl Ui {
    pub(super) fn refresh_chat_list(&mut self, preserve_scroll: bool) {
        let old = &self.visible_rooms;
        // Keep the selected chat steady when reading it clears its unread count.
        let selected = self.selected_id();
        let held = preserve_scroll
            .then_some(selected.as_deref())
            .flatten()
            .and_then(|id| {
                let (index, previous) = old.iter().enumerate().find(|(_, r)| r.id == id)?;
                let current = self.rooms.model.iter().find(|r| r.id == id)?;
                if previous.unread > 0 && current.unread == 0 {
                    self.hold_read_row = true;
                }
                (self.hold_read_row && previous.pinned == current.pinned)
                    .then_some((current.id, index))
            });
        if !preserve_scroll {
            self.hold_read_row = false;
        }
        let mut next: Vec<_> = self
            .rooms
            .model
            .iter()
            .zip(self.rooms.meta.iter())
            .filter(|(row, _)| {
                let keep_read_room = held.as_ref().is_some_and(|(id, _)| row.id == *id);
                self.filter.passes(row, keep_read_room)
            })
            .collect();
        next.sort_by(|(row_a, a), (row_b, b)| {
            sort_key(row_a, a.timestamp_ms)
                .cmp(&sort_key(row_b, b.timestamp_ms))
                .then_with(|| row_a.id.cmp(&row_b.id))
        });
        if let Some((id, old_index)) = held
            && let Some(index) = next.iter().position(|(row, _)| row.id == id)
        {
            let item = next.remove(index);
            next.insert(old_index.min(next.len()), item);
        }
        let old_len = old.row_count();
        let same_order =
            old_len == next.len() && old.iter().zip(&next).all(|(a, (b, _))| a.id == b.id);
        // Preserve the first visible room and its offset within the row.
        let mut anchor = None;
        if preserve_scroll && !same_order && !next.is_empty() {
            self.app(|a| {
                let index = a.get_chat_list_top_row();
                let offset = a.get_chat_list_top_offset();
                if (index > 0 || offset > 0.0)
                    && let Ok(index) = usize::try_from(index)
                {
                    let top = old.row_data(index);
                    let index = top
                        .and_then(|row| next.iter().position(|(r, _)| r.id == row.id))
                        .unwrap_or(index.min(next.len() - 1));
                    anchor = Some((index, offset));
                }
            });
        }
        let new_len = next.len();
        let mut rows = next.into_iter().map(|(row, _)| row);
        for (index, row) in rows.by_ref().take(old_len).enumerate() {
            if old.row_data(index).as_ref() != Some(&row) {
                old.set_row_data(index, row);
            }
        }
        if new_len > old_len {
            old.extend(rows);
        } else {
            for index in (new_len..old_len).rev() {
                old.remove(index);
            }
        }
        if let Some((index, offset)) = anchor {
            self.scroll_chat_list(index, offset, false);
        } else if !preserve_scroll {
            self.scroll_chat_list(0, 0.0, false);
        }
    }

    pub(super) fn refresh_popup_room(&self) {
        self.app(|a| {
            if a.get_popup_menu() != 3 {
                return;
            }
            let id = a.get_popup_room().id;
            if let Some(row) = self.rooms.model.iter().find(|row| row.id == id) {
                a.set_popup_room(row);
            } else {
                a.set_popup_menu(0);
            }
        });
    }

    fn cycle_chat(&mut self, backwards: bool) {
        let len = self.visible_rooms.row_count();
        if len == 0 {
            return;
        }
        let selected = self.selected_id();
        let current = selected.as_ref().and_then(|id| {
            self.visible_rooms
                .iter()
                .position(|row| row.id.as_str() == id.as_str())
        });
        let next = match (current, backwards) {
            (Some(index), true) => (index + len - 1) % len,
            (Some(index), false) => (index + 1) % len,
            (None, true) => len - 1,
            (None, false) => 0,
        };
        if let Some(row) = self.visible_rooms.row_data(next)
            && selected.as_deref() != Some(row.id.as_str())
        {
            self.select_room(&row.id);
            if let Some(index) = self
                .visible_rooms
                .iter()
                .position(|visible| visible.id == row.id)
            {
                self.scroll_chat_list(index, 0.0, true);
            }
        }
    }

    fn scroll_chat_list(&self, index: usize, offset: f32, ensure_visible: bool) {
        if let Ok(index) = i32::try_from(index) {
            self.app(|a| {
                if !ensure_visible {
                    // A second sync update can arrive before Slint applies the scroll request.
                    a.set_chat_list_top_row(index);
                    a.set_chat_list_top_offset(offset);
                }
                a.set_chat_list_scroll_row(index);
                a.set_chat_list_scroll_offset(offset);
                a.set_chat_list_ensure_visible(ensure_visible);
                a.set_chat_list_scroll_token(a.get_chat_list_scroll_token().wrapping_add(1));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(name: &str, unread: i32, direct: bool) -> RoomRow {
        RoomRow {
            name: name.into(),
            unread,
            direct,
            ..RoomRow::default()
        }
    }

    fn spec(mode: i32, query: &str) -> FilterSpec {
        FilterSpec {
            mode,
            words: crate::search::words(query),
            ..FilterSpec::default()
        }
    }

    #[test]
    fn search_filters_by_name_and_archive() {
        let rooms = [
            room("Café Müller", 0, true),
            room("Family chat", 3, false),
            room("Book club", 0, false),
            RoomRow {
                archived: true,
                ..room("Old club", 5, false)
            },
        ];
        let names = |spec: &FilterSpec| -> Vec<String> {
            rooms
                .iter()
                .filter(|r| spec.passes(r, false))
                .map(|r| r.name.to_string())
                .collect()
        };
        assert_eq!(names(&spec(0, "")).len(), 3);
        assert_eq!(names(&spec(0, "MULLER")), ["Café Müller"]);
        assert_eq!(names(&spec(0, "cafe mul")), ["Café Müller"]);
        assert_eq!(names(&spec(0, "chat family")), ["Family chat"]);
        assert_eq!(names(&spec(1, "")), ["Family chat"]);
        assert_eq!(names(&spec(2, "club")), ["Book club"]);
        assert_eq!(names(&spec(3, "club")), [] as [String; 0]);
        assert_eq!(names(&spec(4, "club")), ["Old club"]);
        assert_eq!(names(&spec(4, "book")), [] as [String; 0]);
    }

    #[test]
    fn pinned_then_unread_then_activity() {
        let read = room("Read", 0, true);
        let unread = room("Unread", 1, true);
        let pinned = RoomRow {
            pinned: true,
            ..room("Pinned", 0, true)
        };
        assert!(sort_key(&pinned, 0) < sort_key(&unread, 10));
        assert!(sort_key(&unread, 0) < sort_key(&read, 20));
        assert!(sort_key(&read, 30) < sort_key(&read, 20));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn chat_shortcuts_and_row_menu_receive_input() -> Result<(), Box<dyn std::error::Error>> {
        use std::{cell::Cell, rc::Rc, thread, time::Duration};

        use slint::{
            ComponentHandle as _, LogicalPosition, LogicalSize, ModelRc, PhysicalSize, VecModel,
            platform::{
                Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
                software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel},
            },
        };

        struct TestPlatform(Rc<MinimalSoftwareWindow>);
        impl Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }

        let renderer = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(TestPlatform(renderer.clone())))?;
        let window = crate::MainWindow::new()?;
        let app = window.global::<AppState>();
        app.set_screen(2);
        let rows: Vec<_> = (0..20)
            .map(|index| RoomRow {
                id: format!("synthetic-room-{index}").into(),
                ..room("Synthetic chat", 0, true)
            })
            .collect();
        app.set_rooms(ModelRc::new(VecModel::from(rows)));
        let cycled = Rc::new(Cell::new(false));
        app.on_cycle_chat({
            let cycled = cycled.clone();
            move |_| cycled.set(true)
        });
        let backed = Rc::new(Cell::new(false));
        app.on_back({
            let backed = backed.clone();
            move || backed.set(true)
        });

        window.show()?;
        let surface = window.window();
        surface.set_size(LogicalSize::new(900.0, 700.0));
        renderer.set_size(PhysicalSize::new(900, 700));
        renderer.draw_if_needed(|renderer| {
            let mut pixels = vec![Rgb565Pixel::default(); 900 * 700];
            renderer.render(&mut pixels, 900);
        });
        // Keyboard: Tab reaches the first button of the chat list (own
        // picture, opens the settings), Enter activates it.
        let settings_opened = Rc::new(Cell::new(false));
        app.on_open_settings({
            let settings_opened = settings_opened.clone();
            move || settings_opened.set(true)
        });
        let tab = |key: Key| {
            surface.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            surface.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        };
        tab(Key::Tab);
        tab(Key::Return);
        assert!(
            settings_opened.get(),
            "Tab then Enter must activate the first button"
        );

        let position = LogicalPosition::new(100.0, 178.0);
        surface.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Right,
        });
        surface.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Right,
        });
        assert_eq!(app.get_popup_menu(), 3);
        assert_eq!(app.get_popup_room().id, "synthetic-room-0");

        let press = |key: Key| surface.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        press(Key::Escape);
        assert_eq!(app.get_popup_menu(), 0);

        press(Key::Control);
        press(Key::Tab);
        assert!(cycled.get());
        surface.dispatch_event(WindowEvent::KeyPressed { text: "k".into() });
        assert!(app.get_focus_chat_search());
        surface.dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });

        slint::platform::update_timers_and_animations();
        thread::sleep(Duration::from_millis(5));
        slint::platform::update_timers_and_animations();
        surface.dispatch_event(WindowEvent::KeyPressed { text: "s".into() });
        assert_eq!(app.get_search_text(), "s");

        app.set_chat_open(true);
        let people = window.global::<crate::People>();
        people.set_confirm(1);
        press(Key::Escape);
        assert_eq!(people.get_confirm(), 0);
        assert_eq!(app.get_search_text(), "s");
        assert!(!backed.get());
        press(Key::Escape);
        assert_eq!(app.get_search_text(), "");
        press(Key::Escape);
        assert!(backed.get());

        surface.dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x: 0.0,
            delta_y: -160.0,
        });
        slint::platform::update_timers_and_animations();
        assert!(app.get_chat_list_top_row() > 0);

        Ok(())
    }
}
