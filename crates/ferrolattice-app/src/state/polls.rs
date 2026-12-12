//! Polls: voting, ending and the "create a poll" dialog (child module of
//! `state`).

use ferrolattice_core::{Command, Text};
use slint::{Model as _, ModelRc, SharedString, VecModel};

use super::{Ui, with};
use crate::AppState;

/// Most answers a poll may have (MSC3381).
const MAX_ANSWERS: usize = 20;
/// Empty answers the dialog starts with.
const START_ANSWERS: usize = 3;

/// The answers typed into the dialog. They are kept here, not read back
/// from the UI model, so typing never rebuilds the fields.
#[derive(Default)]
pub struct PollDraft {
    answers: Vec<String>,
}

pub fn install_callbacks(app: &AppState<'_>) {
    app.on_vote_poll(|index, answer_id| {
        with(|ui| ui.vote_poll(index, &answer_id));
    });
    app.on_end_poll(|index| {
        with(|ui| ui.end_poll(index));
    });
    app.on_poll_create_open(|| {
        with(Ui::open_poll_dialog);
    });
    app.on_poll_answer_edited(|index, text| {
        with(|ui| ui.poll_answer_edited(index, &text));
    });
    app.on_poll_add_answer(|| {
        with(Ui::poll_add_answer);
    });
    app.on_poll_remove_answer(|index| {
        with(|ui| ui.poll_remove_answer(index));
    });
    app.on_poll_create(|question, disclosed| {
        with(|ui| ui.poll_create(&question, disclosed));
    });
}

impl Ui {
    fn poll_item(&self, index: i32) -> Option<(String, String)> {
        let row = self.timeline.model.row_data(usize::try_from(index).ok()?)?;
        Some((self.open_room.clone()?, row.id.to_string()))
    }

    fn vote_poll(&self, index: i32, answer_id: &str) {
        if let Some((room_id, item_id)) = self.poll_item(index) {
            self.send(Command::VotePoll {
                room_id,
                item_id,
                answer_id: answer_id.to_owned(),
            });
        }
    }

    fn end_poll(&self, index: i32) {
        if let Some((room_id, item_id)) = self.poll_item(index) {
            self.send(Command::EndPoll { room_id, item_id });
        }
    }

    fn show_poll_answers(&self) {
        let rows: Vec<SharedString> = self
            .polls
            .answers
            .iter()
            .map(|a| a.as_str().into())
            .collect();
        let filled = self
            .polls
            .answers
            .iter()
            .filter(|a| !a.trim().is_empty())
            .count();
        self.app(|a| {
            a.set_poll_answers(ModelRc::new(VecModel::from(rows)));
            a.set_poll_filled(i32::try_from(filled).unwrap_or(0));
        });
    }

    fn open_poll_dialog(&mut self) {
        if self.open_room.is_none() {
            return;
        }
        self.polls.answers = vec![String::new(); START_ANSWERS];
        self.show_poll_answers();
        self.app(|a| a.set_poll_open(true));
    }

    fn poll_answer_edited(&mut self, index: i32, text: &str) {
        if let Some(slot) = usize::try_from(index)
            .ok()
            .and_then(|i| self.polls.answers.get_mut(i))
        {
            text.clone_into(slot);
        }
        let filled = self
            .polls
            .answers
            .iter()
            .filter(|a| !a.trim().is_empty())
            .count();
        self.app(|a| a.set_poll_filled(i32::try_from(filled).unwrap_or(0)));
    }

    fn poll_add_answer(&mut self) {
        if self.polls.answers.len() < MAX_ANSWERS {
            self.polls.answers.push(String::new());
            self.show_poll_answers();
        }
    }

    fn poll_remove_answer(&mut self, index: i32) {
        if self.polls.answers.len() > 2
            && let Ok(i) = usize::try_from(index)
            && i < self.polls.answers.len()
        {
            self.polls.answers.remove(i);
            self.show_poll_answers();
        }
    }

    fn poll_create(&mut self, question: &str, disclosed: bool) {
        let answers: Vec<Text> = self
            .polls
            .answers
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty())
            .map(Text::new)
            .collect();
        let question = question.trim();
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        if question.is_empty() || answers.len() < 2 {
            return;
        }
        self.send(Command::CreatePoll {
            room_id,
            question: Text::new(question),
            answers,
            disclosed,
        });
        self.polls.answers.clear();
        self.app(|a| a.set_poll_open(false));
    }
}
