use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Effect, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta,
};

use crate::refusal;

const SAVE: &str = "profile-save";
const LOAD: &str = "profile-load";
const DELETE: &str = "profile-delete";
const NAME: &str = "name";
const CURRENT_TAG: &str = "current";
const ACCOUNT_TAG: &str = "account";
const PROFILE_TAG: &str = "profile";
const STATE_VERSION: u64 = 1;
const MAX_SETS: usize = 25;
const MAX_NAME_CHARS: usize = 32;
const DISPLAY_NAME: &str = "global_name";
const PROFILE_KEYS: &[&str] = &["bio", "pronouns", "accent_color", "theme_colors"];
const TEXT_KEYS: &[&str] = &["bio", "pronouns"];

const NAME_OPTION: &[ChatOption] = &[ChatOption {
    name: NAME,
    description: "The set's name",
    kind: ChatOptionKind::Text,
    required: true,
}];

static META: PluginMeta = PluginMeta {
    id: "profile-sets",
    name: "Profile Sets",
    description: "Adds /profile-save, /profile-load and /profile-delete: named sets of your display name, bio, pronouns and profile colours. Avatars and banner images are not kept.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: SAVE,
            description: "Keep your current profile under a name",
            options: NAME_OPTION,
        },
        ChatCommand {
            name: LOAD,
            description: "Put a saved profile back",
            options: NAME_OPTION,
        },
        ChatCommand {
            name: DELETE,
            description: "Delete a saved profile",
            options: NAME_OPTION,
        },
    ],
    settings: &[],
};

struct Set {
    name: String,
    fields: Map<String, Value>,
}

#[derive(Default)]
pub struct ProfileSets {
    sets: Vec<Set>,
    effects: Vec<Effect>,
}

fn fields_of(profile: &Value) -> Option<Map<String, Value>> {
    let user = profile.get("user")?;
    let shown = profile.get("user_profile")?;
    let mut fields = Map::new();

    fields.insert(
        DISPLAY_NAME.to_owned(),
        user.get(DISPLAY_NAME).cloned().unwrap_or_default(),
    );

    for key in PROFILE_KEYS {
        let value = shown.get(*key).or_else(|| user.get(*key)).cloned();
        let value = match value {
            Some(value) if !value.is_null() => value,
            _ if TEXT_KEYS.contains(key) => json!(""),
            _ => Value::Null,
        };

        fields.insert((*key).to_owned(), value);
    }

    Some(fields)
}

fn name_in<'a>(invocation: &ChatInvocation<'a>) -> Option<&'a str> {
    let name = invocation.text(NAME)?.trim();
    let fits = (1..=MAX_NAME_CHARS).contains(&name.chars().count())
        && !name
            .chars()
            .any(|character| character.is_control() || character == '`');

    fits.then_some(name)
}

impl ProfileSets {
    fn find(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();

        self.sets
            .iter()
            .position(|set| set.name.to_lowercase() == wanted)
    }

    fn save(&mut self) {
        let sets: Vec<Value> = self
            .sets
            .iter()
            .map(|set| json!({ "name": set.name, "fields": set.fields }))
            .collect();

        self.effects.push(Effect::Save(json!({
            "version": STATE_VERSION,
            "sets": sets,
        })));
    }

    fn missing(&self) -> String {
        if self.sets.is_empty() {
            return format!("No profile is saved yet; save one with /{SAVE}.");
        }

        let names: Vec<String> = self
            .sets
            .iter()
            .map(|set| format!("`{}`", set.name))
            .collect();

        format!("There is no set by that name. Saved: {}.", names.join(", "))
    }

    fn keep(&mut self, name: &str, fields: Map<String, Value>) -> String {
        let replaced = match self.find(name) {
            Some(index) => {
                self.sets[index].fields = fields;
                true
            }

            None if self.sets.len() >= MAX_SETS => {
                return format!("At most {MAX_SETS} sets are kept; delete one first.");
            }

            None => {
                self.sets.push(Set {
                    name: name.to_owned(),
                    fields,
                });
                false
            }
        };

        self.save();

        if replaced {
            format!("Replaced the set `{name}` with your current profile.")
        } else {
            format!("Saved your profile as `{name}`; put it back with /{LOAD}.")
        }
    }

    fn apply(&self, name: &str, current: &Map<String, Value>) -> CommandReply {
        let Some(index) = self.find(name) else {
            return CommandReply::text(self.missing());
        };
        let wanted = &self.sets[index].fields;
        let differing = |keys: &[&str]| -> Map<String, Value> {
            keys.iter()
                .filter_map(|key| {
                    let value = wanted.get(*key)?;

                    (current.get(*key) != Some(value)).then(|| ((*key).to_owned(), value.clone()))
                })
                .collect()
        };

        let account = differing(&[DISPLAY_NAME]);
        let profile = differing(PROFILE_KEYS);

        let fetches: Vec<Fetch> = [
            (account, "/users/@me", ACCOUNT_TAG),
            (profile, "/users/@me/profile", PROFILE_TAG),
        ]
        .into_iter()
        .filter(|(body, _, _)| !body.is_empty())
        .map(|(body, route, tag)| {
            Fetch::discord(Method::PATCH, route)
                .json(Value::Object(body))
                .tagged(tag)
        })
        .collect();

        if fetches.is_empty() {
            return CommandReply::text(format!("Your profile already matches `{name}`."));
        }

        CommandReply::fetching(fetches)
    }

    fn report(fetched: &[Fetched]) -> String {
        let problems: Vec<String> = fetched
            .iter()
            .filter_map(|item| {
                let part = if item.fetch.tag == ACCOUNT_TAG {
                    "the display name"
                } else {
                    "the bio, pronouns and colours"
                };

                Some(format!("Discord refused {part}: {}.", refusal::of(item)?))
            })
            .collect();

        if problems.is_empty() {
            "Your profile is updated.".to_owned()
        } else {
            problems.join("\n")
        }
    }
}

impl Plugin for ProfileSets {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn syncs_saved_state(&self) -> bool {
        true
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(STATE_VERSION) {
            return;
        }

        self.sets = saved
            .get("sets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|set| {
                Some(Set {
                    name: set.get("name")?.as_str()?.to_owned(),
                    fields: set.get("fields")?.as_object()?.clone(),
                })
            })
            .take(MAX_SETS)
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(name) = name_in(invocation) else {
            return CommandReply::text(format!(
                "A set's name has 1 to {MAX_NAME_CHARS} characters and no backticks."
            ));
        };

        if invocation.command == DELETE {
            let Some(index) = self.find(name) else {
                return CommandReply::text(self.missing());
            };
            let removed = self.sets.remove(index);

            self.save();

            return CommandReply::text(format!("Deleted the set `{}`.", removed.name));
        }

        if invocation.command == LOAD && self.find(name).is_none() {
            return CommandReply::text(self.missing());
        }

        let Some(own) = context.session.user_id else {
            return CommandReply::text("Your account is not known yet; restart Discord.");
        };

        CommandReply::fetching(vec![
            Fetch::discord(
                Method::GET,
                format!("/users/{own}/profile?with_mutual_guilds=false"),
            )
            .tagged(CURRENT_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::default();
        };
        let Some(current) = Fetched::tagged(fetched, CURRENT_TAG) else {
            return CommandReply::text(Self::report(fetched));
        };
        let Some(fields) = current
            .success_json()
            .and_then(|profile| fields_of(&profile))
        else {
            return CommandReply::text("Discord did not send your profile.");
        };
        let Some(name) = name_in(&invocation) else {
            return CommandReply::default();
        };

        if invocation.command == SAVE {
            CommandReply::text(self.keep(name, fields))
        } else {
            self.apply(name, &fields)
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session, Snowflake};

    use super::*;
    use crate::testing::{context, saved};

    fn profile(name: &str, bio: &str, colour: u64) -> Value {
        json!({
            "user": { "global_name": name },
            "user_profile": { "bio": bio, "pronouns": null, "accent_color": colour, "theme_colors": null },
        })
    }

    fn answered(fetch: Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn run(
        plugin: &mut ProfileSets,
        command: &str,
        name: &str,
        current: Option<Value>,
    ) -> CommandReply {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };
        let options = [(NAME.to_owned(), json!(name))];
        let invocation = ChatInvocation {
            command,
            channel_id: Snowflake(2),
            guild_id: None,
            options: &options,
        };

        let asked = plugin.on_chat_command(context(&session), &invocation);

        match (current, asked.fetches.first()) {
            (Some(current), Some(fetch)) => plugin.on_fetched(
                context(&session),
                Invocation::Chat(invocation),
                &[answered(fetch.clone(), 200, current)],
            ),
            _ => asked,
        }
    }

    #[test]
    fn a_saved_set_sends_back_only_what_differs() {
        let mut plugin = ProfileSets::default();

        run(&mut plugin, SAVE, "work", Some(profile("Kim", "hello", 5)));

        let mut restored = ProfileSets::default();

        restored.restore(&saved(&mut plugin).unwrap());

        let same = run(
            &mut restored,
            LOAD,
            "Work",
            Some(profile("Kim", "hello", 5)),
        );
        let changed = run(
            &mut restored,
            LOAD,
            "work",
            Some(profile("Kim", "other", 5)),
        );

        assert!(same.fetches.is_empty());
        assert!(same.content.contains("already matches"));
        assert_eq!(changed.fetches.len(), 1);
        assert_eq!(changed.fetches[0].body, Some(json!({ "bio": "hello" })));
    }

    #[test]
    fn a_different_display_name_goes_to_the_account_and_refusals_are_said() {
        let mut plugin = ProfileSets::default();

        run(&mut plugin, SAVE, "a", Some(profile("Kim", "x", 5)));

        let changed = run(&mut plugin, LOAD, "a", Some(profile("Other", "x", 5)));

        assert_eq!(
            changed.fetches[0].body,
            Some(json!({ "global_name": "Kim" }))
        );

        let report = ProfileSets::report(&[answered(
            changed.fetches[0].clone(),
            400,
            json!({ "message": "Invalid Form Body" }),
        )]);

        assert_eq!(
            report,
            "Discord refused the display name: Invalid Form Body."
        );
    }

    #[test]
    fn sets_are_capped_deleted_and_names_checked() {
        let mut plugin = ProfileSets::default();

        for index in 0..MAX_SETS {
            run(
                &mut plugin,
                SAVE,
                &index.to_string(),
                Some(profile("a", "", 0)),
            );
        }

        assert!(
            run(&mut plugin, SAVE, "more", Some(profile("a", "", 0)))
                .content
                .contains("At most 25")
        );
        assert!(
            run(&mut plugin, DELETE, "3", None)
                .content
                .starts_with("Deleted")
        );
        assert!(
            run(&mut plugin, LOAD, "3", None)
                .content
                .contains("no set by that name")
        );
        assert!(
            run(&mut plugin, SAVE, "a`b", None)
                .content
                .contains("no backticks")
        );
    }
}
