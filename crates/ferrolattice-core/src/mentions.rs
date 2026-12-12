//! Text messages with intentional mentions.
//!
//! The composer writes a mention as a Markdown link to the user's matrix.to
//! permalink (`[@Alex](https://matrix.to/#/@alex:example.org)`). The sent
//! event then carries the link in its HTML, the label alone in its plain
//! body and the user in `m.mentions`.

use matrix_sdk::ruma::{
    OwnedUserId, UserId,
    events::{
        Mentions,
        room::message::{FormattedBody, RoomMessageEventContentWithoutRelation},
    },
};

const PERMALINK: &str = "https://matrix.to/#/";

/// Builds the content of a Markdown text message with its mentions.
pub(crate) fn text_content(markdown: &str) -> RoomMessageEventContentWithoutRelation {
    let (plain, users) = split_mentions(markdown);
    let content = match FormattedBody::markdown(markdown) {
        Some(html) => RoomMessageEventContentWithoutRelation::text_html(plain, html.body),
        None => RoomMessageEventContentWithoutRelation::text_plain(plain),
    };
    content.add_mentions(Mentions::with_user_ids(users))
}

/// The plain text (mention links replaced by their labels) and the
/// mentioned users, each once.
pub(crate) fn split_mentions(markdown: &str) -> (String, Vec<OwnedUserId>) {
    let mut plain = String::with_capacity(markdown.len());
    let mut users: Vec<OwnedUserId> = Vec::new();
    let mut rest = markdown;
    while let Some(start) = rest.find('[') {
        if let Some((label, user, used)) = mention_at(&rest[start..]) {
            plain.push_str(&rest[..start]);
            plain.push_str(label);
            if !users.contains(&user) {
                users.push(user);
            }
            rest = &rest[start + used..];
        } else {
            plain.push_str(&rest[..=start]);
            rest = &rest[start + 1..];
        }
    }
    plain.push_str(rest);
    (plain, users)
}

/// Parses `[label](https://matrix.to/#/@user:server)` at the start of `text`:
/// the label, the user and the length of the link.
fn mention_at(text: &str) -> Option<(&str, OwnedUserId, usize)> {
    let inner = text.strip_prefix('[')?;
    let close = inner.find("](")?;
    let label = &inner[..close];
    if label.is_empty() || label.contains(['[', ']', '\n']) {
        return None;
    }
    let target_start = close + 2;
    let end = inner[target_start..].find(')')?;
    let target = &inner[target_start..target_start + end];
    let id = target.strip_prefix(PERMALINK)?;
    let id = id.split('?').next().unwrap_or(id);
    let user = UserId::parse(id).ok()?;
    // '[' + label + "](" + target + ')'
    Some((label, user, 1 + target_start + end + 1))
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::message::MessageType;

    use super::*;

    #[test]
    fn plain_text_stays_as_is() {
        let (plain, users) = split_mentions("hello [x] (y) **bold** [link](https://a.b)");
        assert_eq!(plain, "hello [x] (y) **bold** [link](https://a.b)");
        assert_eq!(users.len(), 0);
    }

    #[test]
    fn mentions_become_labels_and_users() {
        let text = "hi [@Alex](https://matrix.to/#/@alex:example.org) and \
                    [@Sam](https://matrix.to/#/@sam:example.org), [@Alex](https://matrix.to/#/@alex:example.org)!";
        let (plain, users) = split_mentions(text);
        assert_eq!(plain, "hi @Alex and @Sam, @Alex!");
        let ids: Vec<&str> = users.iter().map(|u| u.as_str()).collect();
        assert_eq!(ids, ["@alex:example.org", "@sam:example.org"]);
    }

    #[test]
    fn room_links_are_not_mentions() {
        let (plain, users) = split_mentions("[room](https://matrix.to/#/#room:example.org)");
        assert_eq!(plain, "[room](https://matrix.to/#/#room:example.org)");
        assert_eq!(users.len(), 0);
    }

    #[test]
    fn content_has_html_link_and_mentions() {
        let content = text_content("hey [@Alex](https://matrix.to/#/@alex:example.org)");
        let text = match &content.msgtype {
            MessageType::Text(text) => Some(text),
            _ => None,
        };
        assert_eq!(text.map(|t| t.body.as_str()), Some("hey @Alex"));
        let html = text
            .and_then(|t| t.formatted.as_ref())
            .map(|f| f.body.as_str());
        assert_eq!(
            html.map(|h| h.contains("<a href=\"https://matrix.to/#/@alex:example.org\">@Alex</a>")),
            Some(true)
        );
        let mentioned: Vec<_> = content
            .mentions
            .as_ref()
            .map(|m| m.user_ids.iter().map(|u| u.as_str()).collect())
            .unwrap_or_default();
        assert_eq!(mentioned, ["@alex:example.org"]);
    }

    #[test]
    fn plain_message_has_empty_mentions() {
        let content = text_content("just text");
        assert!(content.mentions.is_some_and(|m| m.user_ids.is_empty()));
    }
}
