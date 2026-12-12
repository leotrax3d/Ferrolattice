//! Composer additions: the @mention popup and mention links, and drafts per
//! chat (kept when switching chats and, through the backend, across
//! restarts; shown as "Draft: …" in the chat list).

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use ferrolattice_core::{ChatCommand, Command, Draft, Text};
use slint::{Model as _, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::{Ui, people::user_row, with};
use crate::{People, RoomRow};

/// Drafts are stored this long after the last key press.
const DRAFT_DELAY: Duration = Duration::from_millis(1200);
/// Entries of the mention popup.
const MENTION_ROWS: usize = 6;
/// Longest text after "@" that still counts as a mention search.
const MENTION_QUERY_MAX: usize = 40;

#[derive(Default)]
pub struct ComposerExtras {
    mention_rows: Rc<VecModel<crate::UserRow>>,
    /// Byte range of "@query" in the composer text while the popup is open.
    mention_span: Option<(usize, usize)>,
    mention_query: String,
    /// User IDs of the popup rows, in order.
    mention_ids: Vec<String>,
    /// Members were requested for this chat (for the popup).
    members_requested: Option<String>,
    inserted: Vec<InsertedMention>,
    /// The composer text as last reported.
    text: String,
    /// Unsent text per chat, and what the backend has stored.
    drafts: HashMap<String, String>,
    stored: HashMap<String, String>,
    drafts_loaded: bool,
    drafts_touched: HashSet<String>,
    /// Original previews of chat list rows that show a draft.
    originals: HashMap<String, (SharedString, i32, bool)>,
    save_timer: Timer,
}

impl ComposerExtras {
    pub fn attach(&self, people: &People<'_>) {
        people.set_mention_rows(ModelRc::from(Rc::clone(&self.mention_rows)));
    }

    /// Empties everything but keeps the model attached to the window.
    pub fn reset(self) -> Self {
        self.mention_rows.set_vec(Vec::new());
        Self {
            mention_rows: self.mention_rows,
            ..Self::default()
        }
    }
}

pub fn install(people: &People<'_>) {
    people.on_composer_edited(|text, cursor| {
        with(|ui| ui.composer_edited(&text, usize::try_from(cursor).unwrap_or(0)));
    });
    people.on_mention_dismiss(|| {
        with(Ui::close_mentions);
    });
    people.on_mention_move(|step| {
        with(|ui| ui.mention_move(step));
    });
    people.on_mention_pick(|index| {
        with(|ui| ui.mention_pick(index));
    });
}

/// The "@query" that ends at `cursor`: its start and the query. The "@" must
/// start the text or follow whitespace; the query has no whitespace.
pub(super) fn mention_query(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.len() > MENTION_QUERY_MAX || query.contains(char::is_whitespace) {
        return None;
    }
    let starts_word = before[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    starts_word.then_some((at, query))
}

const MENTION_TARGET: &str = "https://matrix.to/#/";

struct InsertedMention {
    range: Range<usize>,
    user_id: String,
}

/// Keeps the mentions outside the changed range attached to their text.
fn adjust_mentions(old: &str, new: &str, mentions: &mut Vec<InsertedMention>) {
    let common = |left: char, right: char| (left == right).then_some(left.len_utf8());
    let prefix = old
        .chars()
        .zip(new.chars())
        .map_while(|(l, r)| common(l, r))
        .sum::<usize>();
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .map_while(|(l, r)| common(l, r))
        .sum::<usize>();
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    mentions.retain_mut(|mention| {
        if mention.range.end <= prefix {
            return true;
        }
        if mention.range.start >= old_end {
            mention.range =
                new_end + (mention.range.start - old_end)..new_end + (mention.range.end - old_end);
            return true;
        }
        false
    });
}

/// Turns selected occurrences into links to the users' Matrix permalinks.
fn link_mentions(text: &str, mentions: &[InsertedMention]) -> String {
    use std::fmt::Write as _;

    let mut output = String::new();
    let mut end = 0;
    for mention in mentions {
        let Some(label) = text.get(mention.range.clone()) else {
            continue;
        };
        output.push_str(&text[end..mention.range.start]);
        let _ = write!(output, "[{label}]({MENTION_TARGET}{})", mention.user_id);
        end = mention.range.end;
    }
    output.push_str(&text[end..]);
    output
}

/// Restores the labels and their identities from a stored draft.
fn restore_mentions(mut stored: &str) -> (String, Vec<InsertedMention>) {
    let mut text = String::new();
    let mut mentions = Vec::new();
    let separator = "](https://matrix.to/#/";
    while let Some(open) = stored.find("[@") {
        text.push_str(&stored[..open]);
        let candidate = &stored[open + 1..];
        let link = candidate.split_once(separator).and_then(|(label, target)| {
            let (user_id, rest) = target.split_once(')')?;
            (!label.contains(['[', ']', '\n'])
                && user_id.starts_with('@')
                && user_id.contains(':')
                && !user_id.contains(char::is_whitespace))
            .then_some((label, user_id, rest))
        });
        if let Some((label, user_id, rest)) = link {
            let start = text.len();
            text.push_str(label);
            mentions.push(InsertedMention {
                range: start..text.len(),
                user_id: user_id.to_owned(),
            });
            stored = rest;
        } else {
            text.push('[');
            stored = candidate;
        }
    }
    text.push_str(stored);
    (text, mentions)
}

/// The label of a mention: "@" and the name without Markdown brackets.
fn mention_label(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '\\' | '\n' | '\r'))
        .collect();
    format!("@{}", clean.trim())
}

fn draft_preview(text: &str) -> String {
    restore_mentions(text)
        .0
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect()
}

impl Ui {
    // ---- mentions ----

    fn composer_edited(&mut self, text: &str, cursor: usize) {
        let extras = &mut self.people.extras;
        adjust_mentions(&extras.text, text, &mut extras.inserted);
        text.clone_into(&mut extras.text);
        self.draft_changed();
        match mention_query(text, cursor) {
            Some((at, query)) => {
                self.people.extras.mention_span = Some((at, cursor));
                query.clone_into(&mut self.people.extras.mention_query);
                self.request_members();
                self.refresh_mention_rows();
            }
            None => self.close_mentions(),
        }
    }

    fn request_members(&mut self) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        let known = self.people.members_of(&room_id).is_some();
        if !known && self.people.extras.members_requested.as_deref() != Some(room_id.as_str()) {
            self.people.extras.members_requested = Some(room_id.clone());
            self.chat(ChatCommand::LoadMembers { room_id });
        }
    }

    /// Fills the popup from the members of the open chat.
    pub(super) fn refresh_mention_rows(&mut self) {
        if self.people.extras.mention_span.is_none() {
            return;
        }
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        let query = self.people.extras.mention_query.to_lowercase();
        let Some(members) = self.people.members_of(&room_id) else {
            return;
        };
        let matches: Vec<_> = members
            .iter()
            .filter(|m| !m.is_own && !m.invited)
            .filter(|m| {
                query.is_empty()
                    || m.user.user_id.to_lowercase().contains(&query)
                    || m.user
                        .display_name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&query))
            })
            .take(MENTION_ROWS)
            .map(|m| m.user.clone())
            .collect();
        let rows: Vec<_> = matches
            .iter()
            .map(|u| user_row(u, &self.avatars, false))
            .collect();
        self.people.extras.mention_ids = matches.into_iter().map(|u| u.user_id).collect();
        let count = i32::try_from(rows.len()).unwrap_or_default();
        self.people.extras.mention_rows.set_vec(rows);
        self.people_global(|p| {
            if p.get_mention_index() >= count {
                p.set_mention_index(0);
            }
            p.set_mention_open(count > 0);
        });
    }

    /// Members of a chat arrived (for the popup).
    pub(super) fn members_arrived(&mut self, room_id: &str) {
        if self.open_room.as_deref() == Some(room_id) {
            self.refresh_mention_rows();
        }
    }

    pub(super) fn close_mentions(&mut self) {
        self.people.extras.mention_span = None;
        self.people.extras.mention_ids.clear();
        self.people.extras.mention_rows.set_vec(Vec::new());
        self.people_global(|p| {
            p.set_mention_open(false);
            p.set_mention_index(0);
        });
    }

    fn mention_move(&mut self, step: i32) {
        let count = i32::try_from(self.people.extras.mention_ids.len()).unwrap_or(0);
        if count == 0 {
            return;
        }
        self.people_global(|p| {
            p.set_mention_index((p.get_mention_index() + step).rem_euclid(count));
        });
    }

    fn mention_pick(&mut self, index: i32) {
        let Some((at, end)) = self.people.extras.mention_span else {
            return;
        };
        let Some(user_id) = usize::try_from(index)
            .ok()
            .and_then(|i| self.people.extras.mention_ids.get(i))
            .cloned()
        else {
            return;
        };
        let room_id = self.open_room.clone().unwrap_or_default();
        let name = self
            .people
            .members_of(&room_id)
            .and_then(|members| members.iter().find(|m| m.user.user_id == user_id))
            .map_or_else(|| user_id.clone(), |m| crate::convert::user_name(&m.user));
        let text = self.people.extras.text.clone();
        let (Some(head), Some(tail)) = (text.get(..at), text.get(end..)) else {
            return;
        };
        let mut label = mention_label(&name);
        if label == "@" {
            label.clone_from(&user_id);
        }
        let new_text = format!("{head}{label} {tail}");
        let cursor = at + label.len() + 1;
        let extras = &mut self.people.extras;
        adjust_mentions(&text, &new_text, &mut extras.inserted);
        let position = extras
            .inserted
            .partition_point(|mention| mention.range.start < at);
        extras.inserted.insert(
            position,
            InsertedMention {
                range: at..cursor - 1,
                user_id,
            },
        );
        new_text.clone_into(&mut extras.text);
        self.close_mentions();
        self.draft_changed();
        self.people_global(|p| {
            p.set_replace_text(new_text.as_str().into());
            p.set_replace_cursor(i32::try_from(cursor).unwrap_or(0));
            p.set_replace_token(p.get_replace_token().wrapping_add(1));
        });
    }

    /// The text about to be sent, with mention links; forgets the mentions.
    pub(super) fn composer_sending(&mut self, text: &str) -> String {
        let extras = &mut self.people.extras;
        adjust_mentions(&extras.text, text, &mut extras.inserted);
        let linked = link_mentions(text, &extras.inserted);
        self.reset_composer_extras();
        if !self.editing()
            && let Some(room_id) = self.open_room.clone()
        {
            self.write_draft(&room_id, String::new());
            self.store_draft(&room_id);
        }
        linked
    }

    // ---- drafts ----

    pub(super) fn editing(&self) -> bool {
        self.window.upgrade().is_some_and(|w| {
            slint::ComponentHandle::global::<crate::AppState>(&w).get_compose_mode() == 2
        })
    }

    fn draft_changed(&mut self) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        if self.editing() {
            return;
        }
        let extras = &self.people.extras;
        let text = link_mentions(&extras.text, &extras.inserted);
        self.write_draft(&room_id, text);
        self.people
            .extras
            .save_timer
            .start(TimerMode::SingleShot, DRAFT_DELAY, || {
                with(|ui| {
                    if let Some(room_id) = ui.open_room.clone() {
                        ui.store_draft(&room_id);
                    }
                });
            });
    }

    fn write_draft(&mut self, room_id: &str, text: String) {
        let extras = &mut self.people.extras;
        if !extras.drafts_loaded {
            extras.drafts_touched.insert(room_id.to_owned());
        }
        if text.trim().is_empty() {
            extras.drafts.remove(room_id);
        } else {
            extras.drafts.insert(room_id.to_owned(), text);
        }
    }

    pub(super) fn reset_composer_extras(&mut self) {
        self.people.extras.inserted.clear();
        self.people.extras.text.clear();
        self.close_mentions();
    }

    /// Sends the draft of `room_id` to the backend if it changed.
    fn store_draft(&mut self, room_id: &str) {
        let extras = &mut self.people.extras;
        let current = extras.drafts.get(room_id).cloned().unwrap_or_default();
        let stored = extras.stored.get(room_id).cloned().unwrap_or_default();
        if current == stored {
            return;
        }
        if current.is_empty() {
            extras.stored.remove(room_id);
        } else {
            extras.stored.insert(room_id.to_owned(), current.clone());
        }
        self.send(Command::Chat(ChatCommand::SaveDraft {
            room_id: room_id.to_owned(),
            text: Text::new(current),
        }));
    }

    /// Before the selected chat changes: keep the old chat's draft and show
    /// it in the list; the new chat's draft is restored by `draft_restore`.
    pub(super) fn draft_leave(&mut self) {
        self.people.extras.save_timer.stop();
        self.reset_composer_extras();
        self.people.extras.members_requested = None;
        if let Some(room_id) = self.open_room.clone() {
            self.store_draft(&room_id);
            self.open_room = None;
            self.refresh_draft_row(&room_id);
            self.open_room = Some(room_id);
        }
    }

    /// After a chat was opened: put its draft into the composer.
    pub(super) fn draft_restore(&mut self) {
        let text = match self.open_room.clone() {
            Some(room_id) => {
                self.refresh_draft_row(&room_id);
                self.people
                    .extras
                    .drafts
                    .get(&room_id)
                    .cloned()
                    .unwrap_or_default()
            }
            None => String::new(),
        };
        let (text, mentions) = restore_mentions(&text);
        self.people.extras.inserted = mentions;
        text.clone_into(&mut self.people.extras.text);
        self.app(|a| {
            a.set_composer_prefill(text.as_str().into());
            a.set_composer_prefill_token(a.get_composer_prefill_token().wrapping_add(1));
        });
    }

    pub(super) fn drafts_loaded(&mut self, drafts: Vec<Draft>) {
        for draft in drafts {
            let text = draft.text.into_string();
            self.people
                .extras
                .stored
                .insert(draft.room_id.clone(), text.clone());
            // A draft typed or cleared since startup wins.
            if self.people.extras.drafts_touched.contains(&draft.room_id) {
                self.store_draft(&draft.room_id);
            } else {
                self.people
                    .extras
                    .drafts
                    .insert(draft.room_id.clone(), text);
                if self.open_room.as_deref() == Some(draft.room_id.as_str()) && !self.editing() {
                    self.draft_restore();
                }
            }
            self.refresh_draft_row(&draft.room_id);
        }
        self.people.extras.drafts_loaded = true;
        self.people.extras.drafts_touched.clear();
    }

    /// Shows or hides the draft in the chat list row of `room_id`.
    fn refresh_draft_row(&mut self, room_id: &str) {
        let Some(index) = self.rooms.model.iter().position(|r| r.id == room_id) else {
            return;
        };
        let Some(mut row) = self.rooms.model.row_data(index) else {
            return;
        };
        let was = row.draft;
        self.decorate_room_row(&mut row);
        if row.draft || was {
            if let Some(visible) = self.visible_rooms.iter().position(|r| r.id == room_id) {
                self.visible_rooms.set_row_data(visible, row.clone());
            }
            self.rooms.model.set_row_data(index, row);
        }
    }

    /// Puts the chat's draft into a room list row, or restores its preview.
    pub(super) fn decorate_room_row(&mut self, row: &mut RoomRow) {
        let open = self.open_room.clone();
        self.people.extras.decorate(row, open.as_deref());
    }
}

impl ComposerExtras {
    /// Puts the chat's draft into a fresh or existing room list row (not for
    /// the open chat `open`), or restores the message preview.
    pub fn decorate(&mut self, row: &mut RoomRow, open: Option<&str>) {
        let id = row.id.to_string();
        let draft = (open != Some(id.as_str()) && !row.invite)
            .then(|| self.drafts.get(&id))
            .flatten()
            .map(|text| draft_preview(text))
            .filter(|text| !text.is_empty());
        match draft {
            Some(text) => {
                if !row.draft {
                    self.originals
                        .insert(id, (row.preview.clone(), row.preview_kind, row.is_own));
                }
                row.preview = text.into();
                row.preview_kind = 0;
                row.is_own = false;
                row.draft = true;
            }
            None if row.draft => {
                if let Some((preview, kind, own)) = self.originals.remove(&id) {
                    row.preview = preview;
                    row.preview_kind = kind;
                    row.is_own = own;
                }
                row.draft = false;
            }
            None => {
                // A fresh row: forget an outdated original.
                self.originals.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_query_needs_word_start() {
        assert_eq!(mention_query("hi @al", 6), Some((3, "al")));
        assert_eq!(mention_query("@", 1), Some((0, "")));
        assert_eq!(mention_query("mail@host", 9), None);
        assert_eq!(mention_query("hi @al ex", 9), None);
        // Cursor before the end.
        assert_eq!(mention_query("@sam and more", 4), Some((0, "sam")));
    }

    #[test]
    fn only_selected_occurrences_become_links() {
        let mut text = "hey @Alex Meyer, @Alex Meyer!".to_owned();
        let mut mentions = vec![InsertedMention {
            range: 4..15,
            user_id: "@alex:example.org".to_owned(),
        }];
        let new = format!("Hi! {text}");
        adjust_mentions(&text, &new, &mut mentions);
        text = new;
        let draft = link_mentions(&text, &mentions);
        assert_eq!(
            draft,
            "Hi! hey [@Alex Meyer](https://matrix.to/#/@alex:example.org), @Alex Meyer!"
        );
        let (restored, mentions) = restore_mentions(&draft);
        assert_eq!(restored, text);
        assert_eq!(link_mentions(&restored, &mentions), draft);
    }

    #[test]
    fn labels_drop_brackets() {
        assert_eq!(mention_label("[Bot] Sam"), "@Bot Sam");
        assert_eq!(draft_preview("\n first line\nsecond"), " first line");
    }
}
