//! The space bar: which space is selected, folding of nested spaces, the
//! room filter and browsing / joining the chats of a space.

use std::{collections::HashSet, rc::Rc};

use ferrolattice_core::{Command, SpaceChild, SpaceSummary};
use slint::{Model as _, ModelRc, VecModel};

use super::{Ui, with};
use crate::{AppState, SpaceChildRow, SpaceRow, convert};

/// State of the space bar and the browse dialog.
#[derive(Default)]
pub struct SpacesState {
    all: Vec<SpaceSummary>,
    expanded: HashSet<String>,
    /// `None` shows all chats.
    selected: Option<String>,
    rows: Rc<VecModel<SpaceRow>>,
    browse_rows: Rc<VecModel<SpaceChildRow>>,
    browse_children: Vec<SpaceChild>,
    /// Space shown in the browse dialog.
    browsing: Option<String>,
    joining: HashSet<String>,
}

impl SpacesState {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Hooks the models into the window.
    pub fn attach(&self, app: &AppState<'_>) {
        app.set_spaces(ModelRc::from(Rc::clone(&self.rows)));
        app.set_browse_rows(ModelRc::from(Rc::clone(&self.browse_rows)));
    }
}

pub fn install_callbacks(app: &AppState<'_>) {
    app.on_space_clicked(|id| {
        with(|ui| ui.select_space((!id.is_empty()).then(|| id.to_string())));
    });
    app.on_space_toggled(|id| {
        with(|ui| ui.toggle_space(&id));
    });
    app.on_browse_space(|| {
        with(Ui::open_browse);
    });
    app.on_browse_close(|| {
        with(Ui::close_browse);
    });
    app.on_browse_join(|id| {
        with(|ui| ui.join_space_room(&id));
    });
    app.on_browse_open_room(|id| {
        with(|ui| ui.browse_open_room(&id));
    });
}

impl Ui {
    /// A new list of spaces arrived.
    pub(super) fn on_spaces(&mut self, spaces: Vec<SpaceSummary>) {
        self.spaces.all = spaces;
        let gone = self
            .spaces
            .selected
            .as_ref()
            .is_some_and(|id| !self.spaces.all.iter().any(|s| &s.room_id == id));
        if gone {
            self.select_space(None);
        } else {
            self.apply_space_filter(true);
        }
        self.refresh_spaces();
    }

    /// Rebuilds the visible rows of the space bar (few entries).
    pub(super) fn refresh_spaces(&mut self) {
        let unread: HashSet<String> = self
            .rooms
            .model
            .iter()
            .filter(|room| room.unread > 0 && !room.muted)
            .map(|room| room.id.to_string())
            .collect();
        let state = &self.spaces;
        let parents_expanded = |space: &SpaceSummary| {
            let mut parent = space.parent_id.as_ref();
            while let Some(id) = parent {
                if !state.expanded.contains(id) {
                    return false;
                }
                parent = state
                    .all
                    .iter()
                    .find(|s| &s.room_id == id)
                    .and_then(|s| s.parent_id.as_ref());
            }
            true
        };
        let visible: Vec<&SpaceSummary> = state
            .all
            .iter()
            .filter(|space| parents_expanded(space))
            .collect();
        let rows: Vec<SpaceRow> = visible
            .iter()
            .map(|space| {
                let has_children = state
                    .all
                    .iter()
                    .any(|s| s.parent_id.as_ref() == Some(&space.room_id));
                convert::space_row(
                    space,
                    &mut self.avatars,
                    has_children,
                    state.expanded.contains(&space.room_id),
                    state.selected.as_ref() == Some(&space.room_id),
                    space.room_ids.iter().any(|id| unread.contains(id)),
                )
            })
            .collect();
        self.spaces.rows.set_vec(rows);
    }

    fn apply_space_filter(&mut self, preserve_scroll: bool) {
        let rooms = self.spaces.selected.as_ref().and_then(|id| {
            self.spaces
                .all
                .iter()
                .find(|s| &s.room_id == id)
                .map(|s| s.room_ids.iter().cloned().collect::<HashSet<_>>())
        });
        self.filter.space_rooms = rooms;
        self.refresh_chat_list(preserve_scroll);
    }

    pub(super) fn select_space(&mut self, id: Option<String>) {
        // Opening a space also unfolds it, so its sub-spaces show up.
        if let Some(id) = &id {
            self.spaces.expanded.insert(id.clone());
        }
        let name = id
            .as_ref()
            .and_then(|id| self.spaces.all.iter().find(|s| &s.room_id == id))
            .map(|s| s.name.clone())
            .unwrap_or_default();
        self.spaces.selected.clone_from(&id);
        self.apply_space_filter(false);
        self.refresh_spaces();
        self.app(|a| {
            a.set_selected_space_id(id.unwrap_or_default().into());
            a.set_selected_space_name(name.into());
        });
    }

    fn toggle_space(&mut self, id: &str) {
        if !self.spaces.expanded.remove(id) {
            self.spaces.expanded.insert(id.to_owned());
        }
        self.refresh_spaces();
    }

    fn open_browse(&mut self) {
        let Some(id) = self.spaces.selected.clone() else {
            return;
        };
        let title = self
            .spaces
            .all
            .iter()
            .find(|s| s.room_id == id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        self.spaces.browsing = Some(id.clone());
        self.spaces.browse_children.clear();
        self.spaces.browse_rows.clear();
        self.spaces.joining.clear();
        self.app(|a| {
            a.set_browse_title(title.into());
            a.set_browse_loading(true);
            a.set_browse_open(true);
        });
        self.send(Command::BrowseSpace { space_id: id });
    }

    fn close_browse(&mut self) {
        self.spaces.browsing = None;
        self.app(|a| a.set_browse_open(false));
    }

    pub(super) fn on_space_children(
        &mut self,
        space_id: &str,
        children: Vec<SpaceChild>,
        complete: bool,
    ) {
        if self.spaces.browsing.as_deref() != Some(space_id) {
            return;
        }
        self.spaces.browse_children = children;
        self.refresh_browse_rows();
        self.app(|a| a.set_browse_loading(!complete));
    }

    fn refresh_browse_rows(&self) {
        let rows: Vec<SpaceChildRow> = self
            .spaces
            .browse_children
            .iter()
            .map(|child| {
                convert::space_child_row(
                    child,
                    &self.avatars,
                    self.spaces.joining.contains(&child.room_id),
                )
            })
            .collect();
        self.spaces.browse_rows.set_vec(rows);
    }

    fn join_space_room(&mut self, id: &str) {
        let Some(child) = self.spaces.browse_children.iter().find(|c| c.room_id == id) else {
            return;
        };
        let via = child.via.clone();
        self.spaces.joining.insert(id.to_owned());
        self.refresh_browse_rows();
        self.send(Command::JoinSpaceRoom {
            room_id: id.to_owned(),
            via,
        });
    }

    pub(super) fn on_space_room_joined(&mut self, room_id: &str) {
        self.spaces.joining.remove(room_id);
        for child in &mut self.spaces.browse_children {
            if child.room_id == room_id {
                child.joined = true;
            }
        }
        self.refresh_browse_rows();
    }

    /// A join failed: the "Joining…" buttons come back.
    pub(super) fn space_join_failed(&mut self) {
        if !self.spaces.joining.is_empty() {
            self.spaces.joining.clear();
            self.refresh_browse_rows();
        }
    }

    fn browse_open_room(&mut self, id: &str) {
        // A joined sub-space opens as a space, a chat opens as a chat.
        if self.spaces.all.iter().any(|s| s.room_id == id) {
            self.close_browse();
            self.select_space(Some(id.to_owned()));
            return;
        }
        if self.rooms.model.iter().any(|r| r.id == id) {
            self.close_browse();
            self.select_room(id);
        }
    }

    /// Avatar names of spaces and browse rows changed.
    pub(super) fn refresh_space_avatars(&mut self) {
        self.refresh_spaces();
        if self.spaces.browsing.is_some() {
            self.refresh_browse_rows();
        }
    }

    pub(super) fn reset_spaces(&mut self) {
        self.spaces.all.clear();
        self.spaces.expanded.clear();
        self.spaces.selected = None;
        self.spaces.rows.clear();
        self.spaces.browse_rows.clear();
        self.spaces.browse_children.clear();
        self.spaces.browsing = None;
        self.spaces.joining.clear();
        self.filter.space_rooms = None;
        self.refresh_chat_list(false);
        self.app(|a| {
            a.set_selected_space_id(slint::SharedString::new());
            a.set_browse_open(false);
        });
    }
}
