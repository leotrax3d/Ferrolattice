//! Mock polls and locations: generated messages, voting, ending, and other
//! people voting over time.

use super::{
    Command, Event, Later, LocationInfo, MessageContent, Mock, PollAnswer, PollInfo,
    Text, TimelineItemKind,
};

/// Questions and answers of the generated polls.
const POLLS: [(&str, &[&str]); 3] = [
    (
        "Where shall we meet on Saturday?",
        &["The park", "The lake", "Café Lattice", "Somewhere else"],
    ),
    ("Which day works best?", &["Friday", "Saturday", "Sunday"]),
    (
        "What do we cook for the party?",
        &["Pasta", "Soup", "Pizza", "Salad", "Tacos"],
    ),
];

/// Places of the generated location messages (plain coordinates, no real
/// people).
const PLACES: [(i32, i32, &str); 3] = [
    (51_507_351, -127_758, "Meeting point"),
    (48_858_844, 2_294_351, ""),
    (-33_856_784, 151_215_297, "Harbour view"),
];

/// Votes people in the mock have given to answer `answer` of poll `poll`
/// before the user looked (and the final result of an undisclosed poll).
fn base_votes(poll: usize, answer: usize) -> u32 {
    u32::try_from((poll * 3 + answer * 5 + 1) % 6).unwrap_or(0) + 1
}

/// Generated poll or location number `kind` of message `i`; `None` for other
/// messages.
pub(super) fn sample_content(i: usize) -> Option<MessageContent> {
    let n = i / 61;
    let (poll_index, disclosed, ended) = match i % 61 {
        11 => (n % POLLS.len(), true, false),
        25 => ((n + 1) % POLLS.len(), false, false),
        37 => ((n + 2) % POLLS.len(), true, true),
        47 => {
            let (latitude_e6, longitude_e6, description) = PLACES[n % PLACES.len()];
            return Some(MessageContent::Location(LocationInfo {
                latitude_e6,
                longitude_e6,
                description: Text::new(description),
            }));
        }
        59 => return Some(MessageContent::LiveLocation),
        _ => return None,
    };
    let (question, answers) = POLLS[poll_index];
    let visible = disclosed || ended;
    let answers: Vec<PollAnswer> = answers
        .iter()
        .enumerate()
        .map(|(a, text)| PollAnswer {
            id: format!("a{}", a + 1),
            text: Text::new(*text),
            votes: if visible {
                base_votes(poll_index, a)
            } else {
                0
            },
            own: ended && a == 0,
        })
        .collect();
    let voters = (0..answers.len())
        .map(|a| base_votes(poll_index, a))
        .sum::<u32>();
    Some(MessageContent::Poll(PollInfo {
        question: Text::new(question),
        answers,
        disclosed,
        ended,
        max_selections: 1,
        voters,
        can_end: false,
    }))
}

impl Mock<'_> {
    pub(super) fn handle_poll(&mut self, command: Command) {
        match command {
            Command::CreatePoll {
                room_id,
                question,
                answers,
                disclosed,
            } => {
                let answers: Vec<PollAnswer> = answers
                    .into_iter()
                    .filter(|answer| !answer.as_str().trim().is_empty())
                    .enumerate()
                    .map(|(index, text)| PollAnswer {
                        id: format!("a{}", index + 1),
                        text,
                        votes: 0,
                        own: false,
                    })
                    .collect();
                if answers.len() < 2 || question.as_str().trim().is_empty() {
                    self.emit(Event::Error(crate::UserError::SendFailed));
                    return;
                }
                self.push_own(
                    &room_id,
                    MessageContent::Poll(PollInfo {
                        question,
                        answers,
                        disclosed,
                        ended: false,
                        max_selections: 1,
                        voters: 0,
                        can_end: true,
                    }),
                    None,
                );
                // Somebody votes a little later.
                self.after(2500, Later::PollVotes { room_id, rounds: 3 });
            }
            Command::VotePoll {
                room_id,
                item_id,
                answer_id,
            } => self.modify(&room_id, &item_id, |m| {
                if let MessageContent::Poll(poll) = &mut m.content
                    && !poll.ended
                {
                    let visible = poll.results_visible();
                    let had_vote = poll.answers.iter().any(|a| a.own);
                    for answer in &mut poll.answers {
                        let chosen = answer.id == answer_id;
                        if answer.own && !chosen {
                            answer.own = false;
                            answer.votes = answer.votes.saturating_sub(1);
                        } else if chosen && !answer.own {
                            answer.own = true;
                            if visible {
                                answer.votes += 1;
                            }
                        }
                    }
                    if !had_vote {
                        poll.voters += 1;
                    }
                }
            }),
            Command::EndPoll { room_id, item_id } => self.modify(&room_id, &item_id, |m| {
                if let MessageContent::Poll(poll) = &mut m.content
                    && !poll.ended
                {
                    poll.ended = true;
                    poll.can_end = false;
                    if !poll.disclosed {
                        // Reveal the (made-up) counts.
                        for (index, answer) in poll.answers.iter_mut().enumerate() {
                            answer.votes = base_votes(1, index) + u32::from(answer.own);
                        }
                        poll.voters = poll.answers.iter().map(|a| a.votes).sum();
                    }
                }
            }),
            _ => {}
        }
    }

    /// Other people vote in the open polls of the room.
    pub(super) fn poll_votes(&mut self, room_id: &str, rounds: u32) {
        let Some(open) = self.open.as_ref().filter(|o| o.room_id == room_id) else {
            return;
        };
        let polls: Vec<String> = open
            .items
            .iter()
            .filter(|item| {
                matches!(&item.kind, TimelineItemKind::Message(m)
                    if matches!(&m.content, MessageContent::Poll(p) if !p.ended))
            })
            .map(|item| item.id.clone())
            .collect();
        let pick = usize::try_from(rounds).unwrap_or(0);
        for id in polls {
            self.modify(room_id, &id, |m| {
                if let MessageContent::Poll(poll) = &mut m.content {
                    let index = (pick + poll.voters as usize) % poll.answers.len().max(1);
                    poll.voters += 1;
                    if poll.results_visible() {
                        poll.answers[index].votes += 1;
                    }
                }
            });
        }
        if rounds > 1 {
            self.after(
                4000,
                Later::PollVotes {
                    room_id: room_id.to_owned(),
                    rounds: rounds - 1,
                },
            );
        }
    }

    /// Starts the vote ticker when a room with open polls is opened.
    pub(super) fn schedule_poll_votes(&mut self, room_id: &str) {
        let has_open_poll = self.open.as_ref().is_some_and(|open| {
            open.items.iter().any(|item| {
                matches!(&item.kind, TimelineItemKind::Message(m)
                    if matches!(&m.content, MessageContent::Poll(p) if !p.ended))
            })
        });
        if has_open_poll {
            self.after(
                5000,
                Later::PollVotes {
                    room_id: room_id.to_owned(),
                    rounds: 4,
                },
            );
        }
    }
}

