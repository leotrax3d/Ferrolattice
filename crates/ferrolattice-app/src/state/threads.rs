//! The thread panel: thread list of the open chat, one open thread, replies.

use std::{collections::HashSet, rc::Rc, time::Duration};

use ferrolattice_core::{Command, ListDiff, ThreadEntry, TimelineItem};
use slint::{Model as _, ModelRc, Timer, TimerMode, VecModel};

use super::{Ui, with};
use crate::{
    AppState, ThreadRow, TimelineRow,
    convert::{self, TimelineMeta},
    lists::ListState,
};

/// The thread list is refreshed this long after the chat changed, so a burst
/// of replies causes one request.
const RELOAD_DELAY: Duration = Duration::from_millis(1500);

pub struct ThreadsState {
    list: Rc<VecModel<ThreadRow>>,
    timeline: ListState<TimelineRow, TimelineMeta>,
    /// Event ID of the root of the open thread.
    open_root: Option<String>,
    /// Roots with replies the user has not read, from the last list.
    unread: HashSet<String>,
    /// The newest thread list, for rebuilding rows.
    entries: Vec<ThreadEntry>,
    /// The thread list of the open chat was requested at least once.
    requested: bool,
    reload: Timer,
}

impl ThreadsState {
    pub fn new() -> Self {
        Self {
            list: Rc::new(VecModel::default()),
            timeline: ListState::new(),
            open_root: None,
            unread: HashSet::new(),
            entries: Vec::new(),
            requested: false,
            reload: Timer::default(),
        }
    }

    /// Hooks the models into the window.
    pub fn attach(&self, app: &AppState<'_>) {
        app.set_threads(ModelRc::from(Rc::clone(&self.list)));
        app.set_thread_timeline(ModelRc::from(Rc::clone(&self.timeline.model)));
    }
}

pub fn install_callbacks(app: &AppState<'_>) {
    app.on_open_thread(|index| {
        with(|ui| ui.open_thread_of_row(index));
    });
    app.on_open_thread_list(|| {
        with(Ui::open_thread_list);
    });
    app.on_open_thread_id(|id| {
        with(|ui| ui.open_thread_root(&id));
    });
    app.on_thread_back(|| {
        with(Ui::thread_back);
    });
    app.on_close_thread_panel(|| {
        with(Ui::close_thread_panel);
    });
    app.on_send_thread(|text| {
        with(|ui| ui.send_thread(&text));
    });
}

impl Ui {
    fn open_thread_of_row(&mut self, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(row) = self.timeline.model.row_data(index) else {
            return;
        };
        if !row.event_id.is_empty() {
            self.open_thread_root(&row.event_id);
        }
    }

    fn open_thread_root(&mut self, root: &str) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        self.threads.timeline.clear();
        self.threads.open_root = Some(root.to_owned());
        self.app(|a| a.set_thread_panel(2));
        self.send(Command::OpenThread {
            room_id,
            root_event_id: root.to_owned(),
        });
    }

    fn open_thread_list(&mut self) {
        self.stop_thread();
        self.app(|a| a.set_thread_panel(1));
        self.request_threads();
    }

    fn thread_back(&mut self) {
        self.open_thread_list();
    }

    fn close_thread_panel(&mut self) {
        self.stop_thread();
        self.app(|a| a.set_thread_panel(0));
    }

    /// Closes the open thread (not the panel).
    fn stop_thread(&mut self) {
        if self.threads.open_root.take().is_some() {
            self.send(Command::CloseThread);
        }
        self.threads.timeline.clear();
    }

    fn request_threads(&mut self) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        self.threads.requested = true;
        self.app(|a| a.set_threads_loading(true));
        self.send(Command::LoadThreads { room_id });
    }

    /// Asks for the thread list soon, once for a burst of changes.
    fn schedule_thread_reload(&mut self) {
        if self.threads.reload.running() {
            return;
        }
        self.threads
            .reload
            .start(TimerMode::SingleShot, RELOAD_DELAY, || {
                with(|ui| {
                    if ui.open_room.is_some() {
                        ui.request_threads();
                    }
                });
            });
    }

    fn send_thread(&mut self, text: &str) {
        let (Some(room_id), Some(_)) = (self.open_room.clone(), &self.threads.open_root) else {
            return;
        };
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.send_thread_text(room_id, text);
        self.app(|a| a.set_thread_scroll_token(a.get_thread_scroll_token().wrapping_add(1)));
    }

    fn send_thread_text(&self, room_id: String, text: &str) {
        self.send(Command::SendThreadText {
            room_id,
            body: ferrolattice_core::Text::new(text.to_owned()),
        });
    }

    /// Forgets everything about the previous chat.
    pub(super) fn reset_threads(&mut self) {
        self.threads.timeline.clear();
        self.threads.list.clear();
        self.threads.entries.clear();
        self.threads.open_root = None;
        self.threads.unread.clear();
        self.threads.requested = false;
        self.threads.reload.stop();
        self.app(|a| {
            a.set_thread_panel(0);
            a.set_threads_loading(false);
            a.set_threads_unread(false);
        });
    }

    /// Called after the room timeline changed; `touched` is true if a diff
    /// carried a message that starts a thread.
    pub(super) fn after_room_timeline(&mut self, touched: bool) {
        if !touched {
            return;
        }
        if self.threads.requested {
            self.schedule_thread_reload();
        } else {
            self.request_threads();
        }
        self.apply_thread_marks();
    }

    /// Sets the unread marker on the thread roots in the chat.
    fn apply_thread_marks(&mut self) {
        for (i, meta) in self.timeline.meta.iter().enumerate() {
            let Some(root) = &meta.thread_root else {
                continue;
            };
            let unread = self.threads.unread.contains(root);
            if let Some(mut row) = self.timeline.model.row_data(i)
                && row.thread_unread != unread
            {
                row.thread_unread = unread;
                self.timeline.model.set_row_data(i, row);
            }
        }
    }

    pub(super) fn on_thread_list(&mut self, room_id: &str, threads: &[ThreadEntry]) {
        if self.open_room.as_deref() != Some(room_id) {
            return;
        }
        self.threads.entries = threads.to_vec();
        self.threads.unread = threads
            .iter()
            .filter(|entry| entry.unread)
            // The thread being read right now is read.
            .filter(|entry| self.threads.open_root.as_deref() != Some(entry.root_id.as_str()))
            .map(|entry| entry.root_id.clone())
            .collect();
        self.refresh_thread_rows();
        let any = !self.threads.unread.is_empty();
        self.app(|a| {
            a.set_threads_loading(false);
            a.set_threads_unread(any);
        });
        self.apply_thread_marks();
    }

    /// Rebuilds the thread list rows (also when an avatar arrived).
    pub(super) fn refresh_thread_rows(&self) {
        let rows: Vec<ThreadRow> = self
            .threads
            .entries
            .iter()
            .map(|entry| convert::thread_row(entry, &self.avatars))
            .collect();
        self.threads.list.set_vec(rows);
    }

    pub(super) fn threads_failed(&mut self) {
        self.app(|a| a.set_threads_loading(false));
    }

    pub(super) fn on_thread_timeline(
        &mut self,
        room_id: &str,
        root: &str,
        diffs: Vec<ListDiff<TimelineItem>>,
    ) {
        if self.open_room.as_deref() != Some(room_id)
            || self.threads.open_root.as_deref() != Some(root)
        {
            return;
        }
        let mut changed = false;
        let mut at_end = false;
        for diff in diffs {
            let before = self.threads.timeline.meta.len();
            changed = true;
            let avatars = &self.avatars;
            let crypto = &self.crypto;
            let touched = self.threads.timeline.apply(diff, |item| {
                crypto.mark(convert::timeline_row(&item, true, avatars))
            });
            if let crate::lists::Touched::Range(_, to) = touched {
                at_end |= to + 1 >= before;
            } else {
                at_end = true;
            }
        }
        if changed && at_end {
            self.app(|a| a.set_thread_scroll_token(a.get_thread_scroll_token().wrapping_add(1)));
            // The user is looking at it: it counts as read.
            if self.can_mark_read() {
                self.send(Command::MarkThreadAsRead {
                    room_id: room_id.to_owned(),
                });
                if self.threads.unread.remove(root) {
                    let any = !self.threads.unread.is_empty();
                    self.app(|a| a.set_threads_unread(any));
                    self.apply_thread_marks();
                }
            }
        }
    }

    pub(super) fn thread_avatar_loaded(&mut self, mxc: &str, image: &slint::Image) {
        for (i, meta) in self.threads.timeline.meta.iter().enumerate() {
            if meta.avatar_url.as_deref() != Some(mxc) {
                continue;
            }
            if let Some(mut row) = self.threads.timeline.model.row_data(i) {
                row.avatar = image.clone();
                row.has_avatar = true;
                self.threads.timeline.model.set_row_data(i, row);
            }
        }
        self.refresh_thread_rows();
    }
}

/// Whether a diff carries a message that starts a thread.
pub fn touches_thread(diff: &ListDiff<TimelineItem>) -> bool {
    let starts = |item: &TimelineItem| matches!(&item.kind, ferrolattice_core::TimelineItemKind::Message(m) if m.thread_replies > 0);
    match diff {
        ListDiff::Append(items) | ListDiff::Reset(items) => items.iter().any(starts),
        ListDiff::PushFront(item)
        | ListDiff::PushBack(item)
        | ListDiff::Insert { value: item, .. }
        | ListDiff::Set { value: item, .. } => starts(item),
        // Removing a root changes the marks too.
        ListDiff::Remove { .. } | ListDiff::Clear => true,
        _ => false,
    }
}
