//! Search inside the open chat: the query is sent after a short pause, the
//! results fill a list, and picking one jumps to the message (older history
//! is loaded first when needed) and highlights it.

use std::{rc::Rc, time::Duration};

use ferrolattice_core::{ChatCommand, SearchHit, Text};
use slint::{Model as _, ModelRc, VecModel};

use super::{Ui, with};
use crate::{AppState, SearchRow, convert, format};

/// Pause after the last key before the search is sent.
const DEBOUNCE: Duration = Duration::from_millis(350);
/// Longest snippet shown per result.
const SNIPPET: usize = 220;

/// State of the chat search.
#[derive(Default)]
pub struct SearchState {
    rows: Rc<VecModel<SearchRow>>,
    hits: Vec<SearchHit>,
    /// The query the results (or the running request) belong to.
    query: String,
    debounce: slint::Timer,
    jump_timer: slint::Timer,
    /// A message that is being loaded to jump to it.
    pending_jump: Option<String>,
}

impl SearchState {
    pub fn attach(&self, app: &AppState<'_>) {
        app.set_msg_search_results(ModelRc::from(Rc::clone(&self.rows)));
    }
}

pub fn install_callbacks(app: &AppState<'_>) {
    app.on_msg_search(|query| {
        with(|ui| ui.search_typed(query.as_str()));
    });
    app.on_msg_search_jump(|index| {
        with(|ui| ui.search_jump(index));
    });
    app.on_msg_search_close(|| {
        with(Ui::search_reset);
    });
}

impl Ui {
    fn search_typed(&mut self, query: &str) {
        let query = query.trim().to_owned();
        if query == self.search.query {
            return;
        }
        self.search.debounce.stop();
        self.search.query.clone_from(&query);
        self.search.hits.clear();
        self.search.rows.clear();
        self.app(|a| {
            a.set_msg_search_done(false);
            a.set_msg_search_busy(!query.is_empty());
        });
        if query.is_empty() {
            return;
        }
        self.search
            .debounce
            .start(slint::TimerMode::SingleShot, DEBOUNCE, move || {
                with(Ui::search_send);
            });
    }

    fn search_send(&mut self) {
        let (Some(room_id), false) = (self.open_room.clone(), self.search.query.is_empty()) else {
            return;
        };
        self.chat(ChatCommand::SearchMessages {
            room_id,
            query: Text::new(self.search.query.as_str()),
        });
    }

    pub(super) fn on_message_search(
        &mut self,
        room_id: &str,
        query: &Text,
        hits: Vec<SearchHit>,
        local_only: bool,
    ) {
        if self.open_room.as_deref() != Some(room_id) || query.as_str() != self.search.query {
            return;
        }
        let rows: Vec<SearchRow> = hits
            .iter()
            .map(|hit| {
                let name = convert::user_name(&hit.sender);
                let image = self.avatars.get(hit.sender.avatar_url.as_deref());
                SearchRow {
                    id: hit.event_id.as_str().into(),
                    initials: convert::initials(&name).into(),
                    color_index: convert::color_index(&hit.sender.user_id),
                    sender: name.into(),
                    has_avatar: image.is_some(),
                    avatar: image.unwrap_or_default(),
                    text: hit
                        .body
                        .as_str()
                        .replace('\n', " ")
                        .chars()
                        .take(SNIPPET)
                        .collect::<String>()
                        .into(),
                    time: format!(
                        "{} {}",
                        format::date(hit.timestamp_ms),
                        format::clock(hit.timestamp_ms)
                    )
                    .into(),
                    own: hit.is_own,
                }
            })
            .collect();
        self.search.rows.set_vec(rows);
        self.search.hits = hits;
        self.app(|a| {
            a.set_msg_search_busy(false);
            a.set_msg_search_done(true);
            a.set_msg_search_local_only(local_only);
        });
    }

    /// Clicking a result: close the search and go to the message.
    fn search_jump(&mut self, index: i32) {
        let Some(event_id) = usize::try_from(index)
            .ok()
            .and_then(|i| self.search.hits.get(i))
            .map(|hit| hit.event_id.clone())
        else {
            return;
        };
        let room_id = self.open_room.clone();
        self.search_reset();
        let loaded = self
            .timeline
            .model
            .iter()
            .any(|row| row.event_id == event_id.as_str());
        match (loaded, room_id) {
            (true, _) => self.find_quote(&event_id, 0),
            (false, Some(room_id)) => {
                self.search.pending_jump = Some(event_id.clone());
                self.chat(ChatCommand::LoadUntil { room_id, event_id });
            }
            (false, None) => {}
        }
    }

    pub(super) fn on_event_loaded(&mut self, room_id: &str, event_id: &str, found: bool) {
        if self.open_room.as_deref() != Some(room_id)
            || self.search.pending_jump.as_deref() != Some(event_id)
        {
            return;
        }
        self.search.pending_jump = None;
        if !found {
            self.on_error(43);
            return;
        }
        // Let the timeline diffs of the loaded pages reach the model first.
        let event_id = event_id.to_owned();
        self.search.jump_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(150),
            move || {
                with(|ui| ui.find_quote(&event_id, 0));
            },
        );
    }

    /// Closes the search and forgets query and results.
    pub(super) fn search_reset(&mut self) {
        self.search.debounce.stop();
        self.search.query.clear();
        self.search.hits.clear();
        self.search.rows.clear();
        self.app(|a| {
            a.set_msg_search_open(false);
            a.set_msg_search_busy(false);
            a.set_msg_search_done(false);
            a.set_msg_search_local_only(false);
        });
    }

    pub(super) fn search_room_changed(&mut self) {
        self.search.pending_jump = None;
        self.search.jump_timer.stop();
        self.search_reset();
    }
}
