//! Link preview cards: the first link of a text message gets a card with
//! title, description and picture, fetched through the homeserver. Off in
//! encrypted chats unless the user allows it (Settings → Privacy).

use std::collections::HashMap;

use ferrolattice_core::{ChatCommand, LinkPreview, Text};
use slint::{ComponentHandle as _, Image, Model as _, SharedString};

use super::Ui;
use crate::{People, TimelineRow};

#[derive(Clone)]
enum Entry {
    Pending,
    Missing,
    Ready {
        title: SharedString,
        description: SharedString,
        site: SharedString,
        image: Option<Image>,
    },
}

#[derive(Default)]
pub struct Links {
    cache: HashMap<String, Entry>,
    /// Links to fetch once the current timeline update is applied.
    queue: Vec<String>,
    /// Chats with end-to-end encryption (from the room list).
    encrypted: HashMap<String, bool>,
}

impl Links {
    /// Remembers whether a chat is encrypted.
    pub fn note_room(&mut self, room_id: &str, encrypted: Option<bool>) {
        if let Some(encrypted) = encrypted {
            self.encrypted.insert(room_id.to_owned(), encrypted);
        } else {
            self.encrypted.remove(room_id);
        }
    }

    /// Fills the card of a fresh timeline row from the cache, or queues the
    /// link when `allowed`.
    pub fn decorate(&mut self, row: &mut TimelineRow, allowed: bool) {
        if row.link_url.is_empty() || !allowed {
            return;
        }
        if let Some(entry) = self.cache.get(row.link_url.as_str()) {
            fill(row, entry);
        } else {
            let url = row.link_url.to_string();
            self.cache.insert(url.clone(), Entry::Pending);
            self.queue.push(url);
        }
    }
}

fn fill(row: &mut TimelineRow, entry: &Entry) {
    if let Entry::Ready {
        title,
        description,
        site,
        image,
    } = entry
    {
        row.link_title = title.clone();
        row.link_description = description.clone();
        row.link_site = site.clone();
        row.link_has_image = image.is_some();
        row.link_image = image.clone().unwrap_or_default();
    }
}

impl Ui {
    /// Link previews may be fetched for the open chat.
    pub(super) fn link_previews_allowed(&self) -> bool {
        let Some(room_id) = self.open_room.as_deref() else {
            return false;
        };
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        let people = window.global::<People>();
        people.get_link_previews()
            && (self.people.links.encrypted.get(room_id) == Some(&false)
                || people.get_link_previews_encrypted())
    }

    /// Applies changes to privacy settings or to the room's encryption state.
    pub(crate) fn refresh_link_previews(&mut self) {
        let allowed = self.link_previews_allowed();
        let model = &self.timeline.model;
        for index in 0..model.row_count() {
            if let Some(mut row) = model.row_data(index)
                && !row.link_url.is_empty()
            {
                if allowed {
                    self.people.links.decorate(&mut row, true);
                } else {
                    row.link_title = SharedString::new();
                    row.link_description = SharedString::new();
                    row.link_site = SharedString::new();
                    row.link_image = Image::default();
                    row.link_has_image = false;
                }
                model.set_row_data(index, row);
            }
        }
        self.flush_link_requests();
    }

    /// Sends the queued preview requests.
    pub(super) fn flush_link_requests(&mut self) {
        for url in std::mem::take(&mut self.people.links.queue) {
            self.chat(ChatCommand::FetchLinkPreview {
                url: Text::new(url),
            });
        }
    }

    pub(super) fn link_preview_arrived(&mut self, url: &Text, preview: Option<LinkPreview>) {
        let entry = match preview {
            Some(preview) => Entry::Ready {
                title: preview.title.into(),
                description: preview.description.into(),
                site: preview.site.unwrap_or_default().into(),
                image: preview
                    .image
                    .and_then(|path| Image::load_from_path(&path).ok()),
            },
            None => Entry::Missing,
        };
        self.people
            .links
            .cache
            .insert(url.as_str().to_owned(), entry.clone());
        if !matches!(entry, Entry::Ready { .. }) || !self.link_previews_allowed() {
            return;
        }
        let model = &self.timeline.model;
        for index in 0..model.row_count() {
            if let Some(mut row) = model.row_data(index)
                && row.link_url.as_str() == url.as_str()
            {
                fill(&mut row, &entry);
                model.set_row_data(index, row);
            }
        }
    }
}
