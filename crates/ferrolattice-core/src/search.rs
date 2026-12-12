//! Message search inside one chat ([`ChatCommand::SearchMessages`]) and
//! loading history up to a message ([`ChatCommand::LoadUntil`]).
//!
//! Unencrypted chats use the homeserver's `/search`. Encrypted chats cannot be
//! searched by the server, so the events stored on this device (the SDK event
//! cache, already decrypted) are scanned instead. No search index is built:
//! that keeps RAM and binary size small.

use matrix_sdk::{
    Room,
    ruma::api::client::search::search_events::v3::{Categories, Criteria, OrderBy, Request},
};
use serde_json::Value;

use crate::{CoreError, SearchHit, Text, UserError, UserRef};

/// Most hits of one search.
pub(crate) const MAX_HITS: usize = 100;

/// Case-insensitive; every word of the query must occur in the text.
pub(crate) fn matches(body: &str, query: &str) -> bool {
    let body = body.to_lowercase();
    let mut words = query.split_whitespace().peekable();
    words.peek().is_some() && words.all(|word| body.contains(&word.to_lowercase()))
}

/// Like [`parse`], but the text must also match `query`.
pub(crate) fn hit_from_json(json: &str, own_id: &str, query: &str) -> Option<SearchHit> {
    parse(json, own_id).filter(|hit| matches(hit.body.as_str(), query))
}

/// Reads a text message out of the JSON of a (sync) timeline event; edits and
/// everything that is not text are skipped. The sender's name is not known
/// here, only its ID.
pub(crate) fn parse(json: &str, own_id: &str) -> Option<SearchHit> {
    let value: Value = serde_json::from_str(json).ok()?;
    if value.get("type")?.as_str()? != "m.room.message" {
        return None;
    }
    let content = value.get("content")?;
    if !matches!(
        content.get("msgtype")?.as_str()?,
        "m.text" | "m.notice" | "m.emote"
    ) {
        return None;
    }
    if content
        .get("m.relates_to")
        .and_then(|r| r.get("rel_type"))
        .and_then(Value::as_str)
        == Some("m.replace")
    {
        return None;
    }
    let body = content.get("body")?.as_str()?;
    let sender = value.get("sender")?.as_str()?;
    Some(SearchHit {
        event_id: value.get("event_id")?.as_str()?.to_owned(),
        sender: UserRef {
            user_id: sender.to_owned(),
            display_name: None,
            avatar_url: None,
        },
        is_own: sender == own_id,
        timestamp_ms: value.get("origin_server_ts")?.as_u64()?,
        body: Text::new(body),
    })
}

/// Searches `room`; returns the hits (newest first) and whether only local
/// messages were searched.
pub(crate) async fn search(room: &Room, query: &Text) -> Result<(Vec<SearchHit>, bool), CoreError> {
    let own = room.own_user_id().to_string();
    let encrypted = room
        .latest_encryption_state()
        .await
        .map_err(|_| UserError::SearchFailed)?
        .is_encrypted();
    let mut hits = if encrypted {
        local_hits(room, &own, query).await?
    } else {
        server_hits(room, &own, query).await?
    };
    hits.sort_by_key(|hit| std::cmp::Reverse(hit.timestamp_ms));
    hits.truncate(MAX_HITS);
    // Names and pictures from the members the SDK already knows.
    for hit in &mut hits {
        if let Ok(user_id) = matrix_sdk::ruma::UserId::parse(&hit.sender.user_id)
            && let Ok(Some(member)) = room.get_member_no_sync(&user_id).await
        {
            hit.sender.display_name = member.display_name().map(ToOwned::to_owned);
            hit.sender.avatar_url = member.avatar_url().map(ToString::to_string);
        }
    }
    Ok((hits, encrypted))
}

async fn local_hits(room: &Room, own: &str, query: &Text) -> Result<Vec<SearchHit>, CoreError> {
    let cache = room
        .client()
        .event_cache()
        .ok_or(UserError::SearchFailed)?
        .room(room.room_id())
        .await
        .map_err(|_| UserError::SearchFailed)?
        .0;
    let events = cache.events().await.map_err(|_| UserError::SearchFailed)?;
    Ok(events
        .iter()
        .filter_map(|event| hit_from_json(event.raw().json().get(), own, query))
        .collect())
}

async fn server_hits(room: &Room, own: &str, query: &Text) -> Result<Vec<SearchHit>, CoreError> {
    let mut criteria = Criteria::new(query.as_str().to_owned());
    criteria.filter.rooms = Some(vec![room.room_id().to_owned()]);
    criteria.filter.limit = Some(100u32.into());
    criteria.order_by = Some(OrderBy::Recent);
    let mut categories = Categories::new();
    categories.room_events = Some(criteria);
    let response = room
        .client()
        .send(Request::new(categories))
        .await
        .map_err(|error| {
            tracing::warn!(%error, "message search failed");
            UserError::SearchFailed
        })?;
    Ok(response
        .search_categories
        .room_events
        .results
        .iter()
        .filter_map(|result| result.result.as_ref())
        // The server may match stemmed words, so its hits are not re-checked.
        .filter_map(|raw| parse(raw.json().get(), own))
        .collect())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    const EVENT: &str = r#"{"type":"m.room.message","event_id":"$a","sender":"@bob:x.org","origin_server_ts":1700000000000,"content":{"msgtype":"m.text","body":"Lunch at Noon, bring cake"}}"#;

    #[test]
    fn every_word_must_match_ignoring_case() {
        assert!(matches("Lunch at Noon", "noon LUNCH"));
        assert!(!matches("Lunch at Noon", "noon dinner"));
        assert!(!matches("anything", "   "));
    }

    #[test]
    fn reads_text_messages() {
        let hit = hit_from_json(EVENT, "@me:x.org", "cake").expect("hit");
        assert_eq!(hit.event_id, "$a");
        assert_eq!(hit.sender.user_id, "@bob:x.org");
        assert!(!hit.is_own);
        assert_eq!(hit.timestamp_ms, 1_700_000_000_000);
        assert!(
            hit_from_json(EVENT, "@bob:x.org", "cake")
                .expect("hit")
                .is_own
        );
        assert!(hit_from_json(EVENT, "@me:x.org", "pizza").is_none());
    }

    #[test]
    fn skips_edits_and_other_events() {
        let edit = EVENT.replace(
            r#""msgtype":"m.text","#,
            r#""msgtype":"m.text","m.relates_to":{"rel_type":"m.replace","event_id":"$z"},"#,
        );
        assert!(hit_from_json(&edit, "@me:x.org", "cake").is_none());
        let other = EVENT.replace("m.room.message", "m.reaction");
        assert!(hit_from_json(&other, "@me:x.org", "cake").is_none());
        let image = EVENT.replace("m.text", "m.image");
        assert!(hit_from_json(&image, "@me:x.org", "cake").is_none());
    }

    #[test]
    fn server_results_keep_stemmed_matches() {
        let hit = parse(EVENT, "@me:x.org").expect("hit");
        assert_eq!(hit.event_id, "$a");
    }
}
