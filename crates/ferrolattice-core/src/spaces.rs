//! Spaces: the tree of joined spaces for the room filter, the hierarchy of a
//! space for browsing and joining its rooms.
//!
//! The tree is built from the `m.space.child` state of the joined spaces, so
//! it needs no extra request; sliding sync already delivers that state.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use matrix_sdk::{
    Client, RoomState,
    deserialized_responses::SyncOrStrippedState,
    ruma::{
        OwnedServerName, RoomId, RoomOrAliasId,
        events::{SyncStateEvent, space::child::SpaceChildEventContent},
    },
};
use matrix_sdk_ui::spaces::SpaceService;

use crate::{
    CoreError, Event, SpaceChild, SpaceSummary, UserError,
    avatars::Avatars,
    backend::{EventSink, Task},
};

/// Wait this long after a sync before recomputing; syncs arrive in bursts.
const DEBOUNCE: Duration = Duration::from_millis(400);
/// The hierarchy is loaded page by page; stop after this many pages.
const MAX_PAGES: usize = 10;
/// Deepest nesting shown (deeper spaces are shown at this level).
const MAX_DEPTH: u8 = 4;

/// What the tree is built from: one joined space.
#[derive(Debug, Clone)]
pub(crate) struct RawSpace {
    pub room_id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    /// Rooms and spaces named by its `m.space.child` events.
    pub children: Vec<String>,
}

/// Arranges the joined spaces into a tree: parents before children, siblings
/// by name. A space with several parents belongs to the first one (by ID);
/// cycles are cut. `room_ids` of a space holds every room below it.
pub(crate) fn build_tree(raw: &[RawSpace]) -> Vec<SpaceSummary> {
    let by_id: BTreeMap<&str, &RawSpace> = raw.iter().map(|s| (s.room_id.as_str(), s)).collect();
    // Each space gets the first parent that is itself a joined space.
    let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
    for space in by_id.values() {
        for child in &space.children {
            if let Some((child_id, _)) = by_id.get_key_value(child.as_str())
                && *child_id != space.room_id
            {
                parent.entry(child_id).or_insert(space.room_id.as_str());
            }
        }
    }
    // Cut cycles: walking up from a space must end at a root.
    for id in by_id.keys() {
        let mut seen = BTreeSet::from([*id]);
        let mut current = *id;
        while let Some(up) = parent.get(current).copied() {
            if seen.contains(up) {
                parent.remove(up);
                break;
            }
            seen.insert(up);
            current = up;
        }
    }
    let mut roots: Vec<&RawSpace> = by_id
        .values()
        .copied()
        .filter(|s| !parent.contains_key(s.room_id.as_str()))
        .collect();
    let by_name = |a: &&RawSpace, b: &&RawSpace| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.room_id.cmp(&b.room_id))
    };
    roots.sort_by(by_name);
    let mut out = Vec::new();
    for root in roots {
        push_space(root, None, 0, &by_id, &parent, &mut out);
    }
    out
}

fn push_space(
    space: &RawSpace,
    parent_id: Option<&str>,
    depth: u8,
    by_id: &BTreeMap<&str, &RawSpace>,
    parent: &BTreeMap<&str, &str>,
    out: &mut Vec<SpaceSummary>,
) {
    let mut rooms = BTreeSet::new();
    collect_rooms(space, by_id, &mut rooms, &mut BTreeSet::new());
    out.push(SpaceSummary {
        room_id: space.room_id.clone(),
        name: space.name.clone(),
        avatar_url: space.avatar_url.clone(),
        avatar_path: None,
        parent_id: parent_id.map(ToOwned::to_owned),
        depth,
        room_ids: rooms.into_iter().collect(),
    });
    let mut subs: Vec<&RawSpace> = space
        .children
        .iter()
        .filter_map(|c| by_id.get(c.as_str()).copied())
        .filter(|c| parent.get(c.room_id.as_str()) == Some(&space.room_id.as_str()))
        .collect();
    subs.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.room_id.cmp(&b.room_id))
    });
    subs.dedup_by(|a, b| a.room_id == b.room_id);
    for sub in subs {
        push_space(
            sub,
            Some(&space.room_id),
            (depth + 1).min(MAX_DEPTH),
            by_id,
            parent,
            out,
        );
    }
}

/// Adds every non-space room below `space` (sub-spaces are descended into).
fn collect_rooms(
    space: &RawSpace,
    by_id: &BTreeMap<&str, &RawSpace>,
    rooms: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) {
    if !visited.insert(space.room_id.clone()) {
        return;
    }
    for child in &space.children {
        match by_id.get(child.as_str()) {
            Some(sub) => collect_rooms(sub, by_id, rooms, visited),
            None => {
                rooms.insert(child.clone());
            }
        }
    }
}

/// Reads the joined spaces from the client's state.
async fn read_spaces(client: &Client) -> Vec<RawSpace> {
    let mut raw = Vec::new();
    for space in client.joined_space_rooms() {
        let mut children = Vec::new();
        if let Ok(events) = space
            .get_state_events_static::<SpaceChildEventContent>()
            .await
        {
            for event in events {
                if let Ok(SyncOrStrippedState::Sync(SyncStateEvent::Original(event))) =
                    event.deserialize()
                    // Without `via` the child was removed.
                    && !event.content.via.is_empty()
                {
                    children.push(event.state_key.to_string());
                }
            }
        }
        let name = match space.cached_display_name() {
            Some(name) => name.to_string(),
            None => space
                .display_name()
                .await
                .map_or_else(|_| space.room_id().to_string(), |name| name.to_string()),
        };
        raw.push(RawSpace {
            room_id: space.room_id().to_string(),
            name,
            avatar_url: space.avatar_url().map(|url| url.to_string()),
            children,
        });
    }
    raw
}

/// Emits [`Event::Spaces`] now and after every change of the space structure.
pub(crate) fn watch(client: &Client, avatars: Avatars, events: EventSink) -> Task {
    let client = client.clone();
    let mut updates = client.subscribe_to_all_room_updates();
    Task::spawn(async move {
        let mut last: Option<Vec<SpaceSummary>> = None;
        loop {
            let mut tree = build_tree(&read_spaces(&client).await);
            if last.as_ref() != Some(&tree) {
                for space in &mut tree {
                    if let Some(url) = &space.avatar_url {
                        space.avatar_path = avatars.get(url).await;
                    }
                }
                if !events.emit(Event::Spaces(tree.clone())) {
                    break;
                }
                last = Some(tree);
            }
            // Wait for the next sync that touches any room, then let it settle.
            match updates.recv().await {
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
            tokio::time::sleep(DEBOUNCE).await;
            while updates.try_recv().is_ok() {}
        }
    })
}

/// Loads the hierarchy of `space_id` page by page and reports each page.
pub(crate) async fn browse(
    client: &Client,
    space_id: &str,
    avatars: &Avatars,
    events: &EventSink,
) -> Result<(), CoreError> {
    let space_id = RoomId::parse(space_id).map_err(|_| UserError::RoomNotFound)?;
    let service = SpaceService::new(client.clone()).await;
    let list = service.space_room_list(space_id.clone()).await;
    for page in 0..MAX_PAGES {
        list.paginate().await.map_err(|error| {
            tracing::warn!(%error, "space hierarchy failed");
            CoreError::User(UserError::SpaceUnavailable)
        })?;
        let complete = matches!(
            list.pagination_state(),
            matrix_sdk_ui::spaces::room_list::SpaceRoomListPaginationState::Idle {
                end_reached: true
            }
        ) || page + 1 == MAX_PAGES;
        let mut children = Vec::new();
        for room in list.rooms().await {
            if let Some(url) = room.avatar_url.as_ref() {
                avatars.get(url.as_str()).await;
            }
            children.push(SpaceChild {
                room_id: room.room_id.to_string(),
                name: room.display_name,
                topic: room.topic.filter(|t| !t.is_empty()),
                avatar_url: room.avatar_url.map(|url| url.to_string()),
                is_space: room
                    .room_type
                    .as_ref()
                    .is_some_and(|t| matches!(t, matrix_sdk::ruma::room::RoomType::Space)),
                member_count: room.num_joined_members,
                joined: room.state == Some(RoomState::Joined),
                suggested: room.suggested,
                via: room.via.iter().map(ToString::to_string).collect(),
            });
        }
        if !events.emit(Event::SpaceChildren {
            space_id: space_id.to_string(),
            children,
            complete,
        }) || complete
        {
            break;
        }
    }
    Ok(())
}

/// Joins a room of a space through the given servers.
pub(crate) async fn join(client: &Client, room_id: &str, via: &[String]) -> Result<(), CoreError> {
    let room_id = RoomId::parse(room_id).map_err(|_| UserError::RoomNotFound)?;
    let servers: Vec<OwnedServerName> = via
        .iter()
        .filter_map(|server| OwnedServerName::try_from(server.as_str()).ok())
        .collect();
    let target: &RoomOrAliasId = (&*room_id).into();
    client
        .join_room_by_id_or_alias(target, &servers)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "joining a space room failed");
            CoreError::User(UserError::JoinFailed)
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space(id: &str, name: &str, children: &[&str]) -> RawSpace {
        RawSpace {
            room_id: id.to_owned(),
            name: name.to_owned(),
            avatar_url: None,
            children: children.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    #[test]
    fn nested_spaces_collect_all_rooms_below() {
        let tree = build_tree(&[
            space("!b", "Beta", &["!r3"]),
            space("!a", "Alpha", &["!r1", "!r2", "!sub"]),
            space("!sub", "Sub", &["!r4", "!r1"]),
        ]);
        let ids: Vec<_> = tree.iter().map(|s| s.room_id.as_str()).collect();
        assert_eq!(ids, ["!a", "!sub", "!b"]);
        assert_eq!(tree[0].depth, 0);
        assert_eq!(tree[1].depth, 1);
        assert_eq!(tree[1].parent_id.as_deref(), Some("!a"));
        assert_eq!(tree[0].room_ids, ["!r1", "!r2", "!r4"]);
        assert_eq!(tree[1].room_ids, ["!r1", "!r4"]);
        assert_eq!(tree[2].room_ids, ["!r3"]);
    }

    #[test]
    fn cycles_are_cut() {
        let tree = build_tree(&[space("!a", "A", &["!b", "!r"]), space("!b", "B", &["!a"])]);
        assert_eq!(tree.len(), 2);
        assert!(tree[0].parent_id.is_none());
        assert_eq!(tree[1].parent_id.as_deref(), Some("!a"));
        assert_eq!(tree[0].room_ids, ["!r"]);
    }

    #[test]
    fn a_space_naming_itself_is_a_root() {
        let tree = build_tree(&[space("!a", "A", &["!a", "!r"])]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].room_ids, ["!r"]);
    }
}
