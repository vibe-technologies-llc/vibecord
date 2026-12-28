use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, encoding::percent_encode, github};

const CONNECTIONS: &str = "Connections";
const PROFILE_TAG: &str = "profile";
const ORGS_TAG: &str = "orgs";
const LISTINGS_KEPT: usize = 32;
const MAX_ORGS: usize = 15;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

const PLATFORMS: &[(&str, &str)] = &[
    ("amazon-music", "Amazon Music"),
    ("battlenet", "Battle.net"),
    ("bluesky", "Bluesky"),
    ("bungie", "Bungie.net"),
    ("crunchyroll", "Crunchyroll"),
    ("domain", "Domain"),
    ("ebay", "eBay"),
    ("epicgames", "Epic Games"),
    ("facebook", "Facebook"),
    ("github", "GitHub"),
    ("instagram", "Instagram"),
    ("leagueoflegends", "League of Legends"),
    ("mastodon", "Mastodon"),
    ("paypal", "PayPal"),
    ("playstation", "PlayStation Network"),
    ("reddit", "Reddit"),
    ("riotgames", "Riot Games"),
    ("roblox", "Roblox"),
    ("spotify", "Spotify"),
    ("skype", "Skype"),
    ("steam", "Steam"),
    ("tiktok", "TikTok"),
    ("twitch", "Twitch"),
    ("twitter", "X"),
    ("xbox", "Xbox"),
    ("youtube", "YouTube"),
];

static META: PluginMeta = PluginMeta {
    id: "show-connections",
    name: "Show Connections",
    description: "Adds Connections to the Apps menu: the accounts the message author linked to their profile, with links where the service has profile pages. With show_github_orgs on, the GitHub account's name goes to api.github.com.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: CONNECTIONS,
        description: "Lists the author's linked accounts.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        "show_github_orgs",
        "Also list the public organisations of their GitHub account, asked from api.github.com.",
        false,
    )],
};

pub struct ShowConnections {
    github_orgs: bool,
    listings: Bounded<Snowflake, String>,
}

impl Default for ShowConnections {
    fn default() -> Self {
        Self {
            github_orgs: false,
            listings: Bounded::new(LISTINGS_KEPT),
        }
    }
}

fn organisations(fetched: &Fetched) -> String {
    let Some(listed) = fetched.success_json() else {
        return "-# GitHub did not send the organisations.".to_owned();
    };
    let links: Vec<String> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|org| org.get("login").and_then(Value::as_str))
        .filter(|login| github::is_login(login))
        .take(MAX_ORGS)
        .map(|login| format!("[{login}](<https://github.com/{login}>)"))
        .collect();

    if links.is_empty() {
        return "-# No public GitHub organisations.".to_owned();
    }

    format!("**GitHub organisations** · {}", links.join(" · "))
}

fn mastodon_link(handle: &str) -> Option<String> {
    let (user, instance) = handle.trim_start_matches('@').split_once('@')?;

    (!user.is_empty() && !instance.is_empty() && !instance.contains('/'))
        .then(|| format!("https://{instance}/@{user}"))
}

fn link(kind: &str, id: &str, name: &str) -> Option<String> {
    let name_part = percent_encode(name);
    let id_part = percent_encode(id);

    match kind {
        "bluesky" => Some(format!("https://bsky.app/profile/{id_part}")),
        "domain" if !name.contains('/') => Some(format!("https://{name}")),
        "ebay" => Some(format!("https://www.ebay.com/usr/{name_part}")),
        "github" => Some(format!("https://github.com/{name_part}")),
        "instagram" => Some(format!("https://www.instagram.com/{name_part}")),
        "mastodon" => mastodon_link(name),
        "reddit" => Some(format!("https://www.reddit.com/u/{name_part}")),
        "roblox" => Some(format!("https://www.roblox.com/users/{id_part}/profile")),
        "spotify" => Some(format!("https://open.spotify.com/user/{id_part}")),
        "steam" => Some(format!("https://steamcommunity.com/profiles/{id_part}")),
        "tiktok" => Some(format!("https://www.tiktok.com/@{name_part}")),
        "twitch" => Some(format!("https://www.twitch.tv/{name_part}")),
        "twitter" => Some(format!("https://x.com/{name_part}")),
        "youtube" => Some(format!("https://www.youtube.com/channel/{id_part}")),
        _ => None,
    }
}

fn describe(account: &Value) -> Option<String> {
    let kind = account.get("type")?.as_str()?;
    let id = account
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = account
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .replace(['[', ']', '`'], "");
    let platform = PLATFORMS
        .iter()
        .find(|(known, _)| *known == kind)
        .map_or(kind, |(_, label)| label);
    let verified = if account.get("verified").and_then(Value::as_bool) == Some(true) {
        " (verified)"
    } else {
        ""
    };

    Some(match link(kind, id, &name) {
        Some(url) => format!("**{platform}** · [{name}](<{url}>){verified}"),
        None => format!("**{platform}** · `{name}`{verified}"),
    })
}

fn author_of(invocation: &MessageInvocation<'_>) -> Option<Snowflake> {
    invocation
        .message?
        .get("author")
        .and_then(|author| Snowflake::field(author, "id"))
}

impl Plugin for ShowConnections {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.github_orgs = settings.bool("show_github_orgs");
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = author_of(invocation) else {
            return CommandReply::text(UNAVAILABLE);
        };

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, format!("/users/{author}/profile")).tagged(PROFILE_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let author = match invocation {
            Invocation::Message(invocation) => author_of(&invocation),
            Invocation::Chat(_) => None,
        };
        let Some(author) = author else {
            return CommandReply::text(UNAVAILABLE);
        };
        let message = match invocation {
            Invocation::Message(invocation) => invocation.message_id,
            Invocation::Chat(invocation) => invocation.channel_id,
        };

        if let Some(orgs) = Fetched::tagged(fetched, ORGS_TAG) {
            let listing = self.listings.get(&message).cloned().unwrap_or_default();

            self.listings.remove(&message);

            return CommandReply::text(format!("{listing}\n{}", organisations(orgs)));
        }

        let Some(profile) = Fetched::tagged(fetched, PROFILE_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
        else {
            return CommandReply::text("Discord did not send this profile.");
        };

        let lines: Vec<String> = profile
            .get("connected_accounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(describe)
            .collect();

        if lines.is_empty() {
            return CommandReply::text(format!("<@{author}> shows no linked accounts."));
        }

        let listing = format!("**Linked accounts of <@{author}>**\n{}", lines.join("\n"));
        let Some(login) = github::linked_login(&profile).filter(|_| self.github_orgs) else {
            return CommandReply::text(listing);
        };

        self.listings.insert(message, listing);

        CommandReply::fetching(vec![
            Fetch::web(Method::GET, format!("{}/users/{login}/orgs", github::API))
                .header("Accept", "application/vnd.github+json")
                .tagged(ORGS_TAG),
        ])
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context};

    #[test]
    fn linked_accounts_are_listed_with_profile_links() {
        let session = Session::default();
        let message = json!({ "id": "9", "author": { "id": "7" } });
        let invocation = MessageInvocation {
            command: CONNECTIONS,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(&message),
        };
        let mut plugin = ShowConnections::default();

        let asked = plugin.on_message_command(context(&session), &invocation);

        assert_eq!(
            asked.fetches[0].target,
            FetchTarget::Discord {
                route: "/users/7/profile".into()
            }
        );

        let profile = json!({
            "connected_accounts": [
                { "type": "github", "id": "1", "name": "octo cat", "verified": true },
                { "type": "steam", "id": "7656119", "name": "gamer", "verified": true },
                { "type": "mastodon", "id": "2", "name": "@me@social.example", "verified": false },
                { "type": "xbox", "id": "3", "name": "Gamer[Tag]", "verified": true },
                { "type": "newthing", "id": "4", "name": "who", "verified": false },
            ],
        });
        let fetched = [Fetched {
            fetch: asked.fetches[0].clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: profile.to_string().into_bytes(),
            }),
        }];

        let reply = plugin.on_fetched(context(&session), Invocation::Message(invocation), &fetched);

        assert_eq!(
            reply.content,
            "**Linked accounts of <@7>**\n**GitHub** · [octo cat](<https://github.com/octo%20cat>) (verified)\n**Steam** · [gamer](<https://steamcommunity.com/profiles/7656119>) (verified)\n**Mastodon** · [@me@social.example](<https://social.example/@me>)\n**Xbox** · `GamerTag` (verified)\n**newthing** · `who`"
        );
    }

    fn answered(fetch: &Fetch, body: Value) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }
    }

    #[test]
    fn github_organisations_follow_the_accounts_only_when_asked() {
        let session = Session::default();
        let message = json!({ "author": { "id": "7" } });
        let invocation = MessageInvocation {
            command: CONNECTIONS,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(&message),
        };
        let profile = json!({ "connected_accounts": [{ "type": "github", "name": "octo" }] });
        let mut plain = configured(ShowConnections::default(), json!({}));
        let mut asking = configured(
            ShowConnections::default(),
            json!({ "show_github_orgs": true }),
        );

        let lookup = asking
            .on_message_command(context(&session), &invocation)
            .fetches
            .remove(0);
        let found = [answered(&lookup, profile)];

        let quiet = plain.on_fetched(context(&session), Invocation::Message(invocation), &found);
        let next = asking.on_fetched(context(&session), Invocation::Message(invocation), &found);

        assert!(quiet.fetches.is_empty());
        assert_eq!(
            next.fetches[0].target,
            FetchTarget::Web {
                url: "https://api.github.com/users/octo/orgs".into()
            }
        );

        let orgs = [answered(
            &next.fetches[0],
            json!([{ "login": "rust-lang" }]),
        )];
        let reply = asking.on_fetched(context(&session), Invocation::Message(invocation), &orgs);

        assert_eq!(
            reply.content,
            format!(
                "{}\n**GitHub organisations** · [rust-lang](<https://github.com/rust-lang>)",
                quiet.content
            )
        );
    }
}
