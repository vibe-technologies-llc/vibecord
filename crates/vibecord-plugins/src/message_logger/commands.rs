use std::collections::HashMap;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatInvocation, CommandReply, Dispatch, Fetch, Fetched, HookContext, MessageInvocation,
    Snowflake, Timestamp, TimestampStyle,
};

use super::{CLEAR_CHANNEL, CLEAR_EVERYTHING, MessageLogger, NO_TEXT, REMOVE_TAG, SCRUB_TAG};
use crate::{background, target};

impl MessageLogger {
    pub(super) fn clear(&mut self, invocation: &ChatInvocation<'_>) -> CommandReply {
        let channel = match invocation.text("where") {
            Some(CLEAR_EVERYTHING) => None,
            Some(CLEAR_CHANNEL) => Some(invocation.channel_id),
            _ => return CommandReply::text("Choose to clear this channel or everything."),
        };
        let within = |of: Snowflake| channel.is_none_or(|channel| of == channel);

        let mut cleared: HashMap<Snowflake, Snowflake> = self
            .log
            .iter()
            .filter(|logged| within(logged.channel))
            .map(|logged| (logged.id, logged.channel))
            .collect();

        cleared.extend(self.messages.iter().filter_map(|(id, kept)| {
            let of = Snowflake::field(&kept.message, "channel_id")?;
            let changed = kept.deleted_at.is_some() || !kept.history.is_empty();

            (changed && within(of)).then_some((*id, of))
        }));

        let mut removals = Vec::new();

        for (&id, &of) in &cleared {
            if self.is_deleted(id) {
                let mut location = json!({ "id": id.json(), "channel_id": of.json() });

                if let Some(guild) = invocation.guild_id.filter(|_| of == invocation.channel_id) {
                    location["guild_id"] = guild.json();
                }

                removals.push(Dispatch::new("MESSAGE_DELETE", None, location));
                self.forget_message(id);
            } else {
                if let Some(kept) = self.messages.get_mut(&id) {
                    kept.history.clear();
                }

                background::queue(&mut self.pending, self.images.forget_message(id));
            }
        }

        if channel.is_none() {
            background::queue(&mut self.pending, self.images.forget_all());
        }

        self.log.retain(|logged| !within(logged.channel));
        self.save_log();

        removals.sort_by_key(|removal| Snowflake::field(&removal.data, "id"));

        let what = match channel {
            Some(_) => "for this channel",
            None => "everywhere",
        };
        let mut reply =
            CommandReply::text(format!("Cleared {} logged messages {what}.", cleared.len()));

        reply.dispatches = removals;
        reply
    }

    pub(super) fn scrub(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        if invocation.message.is_none() {
            return CommandReply::text(target::UNAVAILABLE);
        }

        let own =
            target::author_of(invocation).is_some_and(|author| context.session.is_self(author));

        if !own {
            return CommandReply::text("Hide From Loggers only works on your own messages.");
        }

        self.scrubbing.insert(invocation.message_id, ());

        CommandReply::fetching_quietly(vec![
            Fetch::discord(Method::PATCH, route_of(invocation))
                .json(json!({ "content": self.placeholder }))
                .tagged(SCRUB_TAG),
        ])
    }

    pub(super) fn continue_scrub(
        &mut self,
        invocation: &MessageInvocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let succeeded = |tag: &str| {
            Fetched::tagged(fetched, tag)
                .and_then(Fetched::response)
                .is_some_and(|response| response.is_success())
        };

        if succeeded(REMOVE_TAG) {
            return CommandReply::quiet();
        }

        if succeeded(SCRUB_TAG) {
            return CommandReply::fetching_quietly(vec![
                Fetch::discord(Method::DELETE, route_of(invocation)).tagged(REMOVE_TAG),
            ]);
        }

        self.scrubbing.remove(&invocation.message_id);

        CommandReply::text(if Fetched::tagged(fetched, REMOVE_TAG).is_some() {
            "The message now shows the placeholder, but Discord refused to delete it."
        } else {
            "Discord refused the edit, so the message was left as it was."
        })
    }

    pub(super) fn history_report(&self, id: Snowflake) -> String {
        let Some(remembered) = self.messages.get(&id) else {
            return "Message Logger has not seen this message change since Discord started."
                .to_owned();
        };

        let mut written_at = id.created_at();
        let mut sections = vec!["**Edit history**".to_owned()];

        for version in &remembered.history {
            sections.push(Self::version_section(&version.content, written_at));
            written_at = version.replaced_at;
        }

        sections.push(Self::version_section(
            Self::content(&remembered.message),
            written_at,
        ));

        if let Some(deleted_at) = remembered.deleted_at {
            sections.push(format!(
                "Deleted {}",
                deleted_at.markdown(TimestampStyle::ShortDateTime)
            ));
        }

        if remembered.history.is_empty() && remembered.deleted_at.is_none() {
            sections.push("-# Not edited while Message Logger watched.".to_owned());
        }

        sections.join("\n")
    }

    pub(super) fn version_section(content: &str, written_at: Timestamp) -> String {
        let quoted = if content.trim().is_empty() {
            format!("> *{NO_TEXT}*")
        } else {
            content
                .lines()
                .map(|line| format!("> {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        };

        format!(
            "{}\n{quoted}",
            written_at.markdown(TimestampStyle::ShortDateTime)
        )
    }

    pub(super) fn changes_of(&self, id: Snowflake) -> Changes {
        let remembered = self.messages.get(&id);
        let logged = self.log.iter().find(|logged| logged.id == id);

        Changes {
            deleted: remembered.is_some_and(|remembered| remembered.deleted_at.is_some())
                || logged.is_some_and(|logged| logged.deleted_at.is_some()),
            edited: remembered.is_some_and(|remembered| !remembered.history.is_empty())
                || logged.is_some_and(|logged| !logged.versions.is_empty()),
        }
    }

    pub(super) fn remove_from_log(&mut self, invocation: &MessageInvocation<'_>) -> CommandReply {
        let id = invocation.message_id;

        let Changes {
            deleted: is_deleted,
            edited: is_edited,
        } = self.changes_of(id);

        if !is_deleted && !is_edited {
            return CommandReply::text(
                "Message Logger has no deletion or edit of this message to remove.",
            );
        }

        self.forget_logged(id);

        let location = location_of(invocation);

        if is_deleted {
            self.messages.remove(&id);
            self.arrival.retain(|kept| *kept != id);

            let removals = self.images.forget_message(id);

            if !removals.is_empty() {
                background::queue(&mut self.pending, removals);
                self.save_log();
            }

            return CommandReply::quiet().with_dispatch(Dispatch::new(
                "MESSAGE_DELETE",
                None,
                location,
            ));
        }

        if let Some(remembered) = self.messages.get_mut(&id) {
            remembered.history.clear();
        }

        if let Some(message) = invocation.message {
            return CommandReply::quiet().with_dispatch(restored(message.clone(), &location));
        }

        let Some(mut message) = self.messages.get(&id).map(|kept| kept.message.clone()) else {
            return CommandReply::text(
                "Removed the earlier versions from the log; they leave the view when Discord next loads the channel.",
            );
        };

        if let Some(message) = message.as_object_mut() {
            message.remove("reactions");
        }

        CommandReply::fetching_quietly(vec![Fetch::discord(
            Method::GET,
            format!(
                "/channels/{}/messages?around={id}&limit=1",
                invocation.channel_id
            ),
        )])
        .with_dispatch(restored(message, &location))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Changes {
    pub(super) deleted: bool,
    pub(super) edited: bool,
}

fn route_of(invocation: &MessageInvocation<'_>) -> String {
    format!(
        "/channels/{}/messages/{}",
        invocation.channel_id, invocation.message_id
    )
}

pub(super) fn location_of(invocation: &MessageInvocation<'_>) -> Value {
    let mut location = json!({
        "id": invocation.message_id.json(),
        "channel_id": invocation.channel_id.json(),
    });

    if let Some(guild) = invocation.guild_id {
        location["guild_id"] = guild.json();
    }

    location
}

pub(super) fn restored(mut message: Value, location: &Value) -> Dispatch {
    if let (Some(message), Some(location)) = (message.as_object_mut(), location.as_object()) {
        for (key, value) in location {
            message.insert(key.clone(), value.clone());
        }
    }

    Dispatch::new("MESSAGE_UPDATE", None, message)
}
