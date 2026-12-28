use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};

use crate::target;

const REPOS: &str = "GitHub Repos";
const PROFILE_TAG: &str = "profile";
const REPOS_TAG: &str = "repos";
const PAGE_SIZE: usize = 100;
const MAX_SHOWN: usize = 15;
const MAX_LOGIN: usize = 39;
const MAX_DESCRIPTION: usize = 80;
const REPOSITORY_PREFIX: &str = "https://github.com/";
const REFUSED_STATUSES: &[u16] = &[403, 429];
const RATE_LIMITED: &str =
    "GitHub refused the request; without a token it allows 60 an hour. Try again later.";

static META: PluginMeta = PluginMeta {
    id: "github-repos",
    name: "GitHub Repos",
    description: "Adds GitHub Repos to the Apps menu: the public repositories of the GitHub account on the author's profile, from api.github.com, which learns the account name.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: REPOS,
        description: "Lists the author's GitHub repositories.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct GithubRepos;

struct Repository<'a> {
    name: &'a str,
    url: &'a str,
    stars: u64,
    language: Option<&'a str>,
    description: Option<&'a str>,
    fork: bool,
}

fn github_login(profile: &Value) -> Option<&str> {
    profile
        .get("connected_accounts")?
        .as_array()?
        .iter()
        .find(|account| account.get("type").and_then(Value::as_str) == Some("github"))?
        .get("name")?
        .as_str()
        .filter(|login| {
            (1..=MAX_LOGIN).contains(&login.len())
                && login
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn repository(value: &Value) -> Option<Repository<'_>> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let url = text("html_url")
        .filter(|url| url.starts_with(REPOSITORY_PREFIX) && !url.contains(['>', ' ', '\n']))?;

    Some(Repository {
        name: text("name")?,
        url,
        stars: value
            .get("stargazers_count")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        language: text("language"),
        description: text("description"),
        fork: value.get("fork").and_then(Value::as_bool) == Some(true),
    })
}

fn line(repository: &Repository<'_>) -> String {
    let mut line = format!(
        "[{}](<{}>) · ★ {}",
        repository.name.replace(['[', ']'], ""),
        repository.url,
        repository.stars
    );

    if let Some(language) = repository.language {
        line.push_str(&format!(" · {language}"));
    }

    if repository.fork {
        line.push_str(" · fork");
    }

    if let Some(description) = repository
        .description
        .filter(|text| !text.trim().is_empty())
    {
        let flat = description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('`', "");
        let mut short: String = flat.chars().take(MAX_DESCRIPTION).collect();

        if short.len() < flat.len() {
            short.push('…');
        }

        line.push_str(&format!("\n-# {short}"));
    }

    line
}

fn describe(author: Snowflake, listing: &Value) -> Option<String> {
    let listed = listing.as_array()?;
    let mut repositories: Vec<Repository<'_>> = listed.iter().filter_map(repository).collect();

    repositories.sort_by(|a, b| b.stars.cmp(&a.stars).then_with(|| a.name.cmp(b.name)));

    if repositories.is_empty() {
        return Some(format!("<@{author}> has no public repositories on GitHub."));
    }

    let mut lines = vec![format!("**Repositories of <@{author}>**")];

    lines.extend(repositories.iter().take(MAX_SHOWN).map(line));

    if listed.len() >= PAGE_SIZE {
        lines.push(format!(
            "-# Sorted among the {PAGE_SIZE} most recently pushed repositories."
        ));
    } else if repositories.len() > MAX_SHOWN {
        lines.push(format!("-# {} more", repositories.len() - MAX_SHOWN));
    }

    Some(lines.join("\n"))
}

impl Plugin for GithubRepos {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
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
            Invocation::Message(invocation) => target::author_of(&invocation),
            Invocation::Chat(_) => None,
        };
        let Some(author) = author else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        if let Some(answer) = Fetched::tagged(fetched, REPOS_TAG) {
            let Some(response) = answer.response() else {
                return CommandReply::text("GitHub did not answer; try again.");
            };

            if REFUSED_STATUSES.contains(&response.status) {
                return CommandReply::text(RATE_LIMITED);
            }

            if response.status == 404 {
                return CommandReply::text("GitHub has no account of that name.");
            }

            return CommandReply::text(
                answer
                    .success_json()
                    .and_then(|listing| describe(author, &listing))
                    .unwrap_or_else(|| "GitHub did not send the repositories.".to_owned()),
            );
        }

        let Some(profile) = Fetched::tagged(fetched, PROFILE_TAG).and_then(Fetched::success_json)
        else {
            return CommandReply::text("Discord did not send this profile.");
        };
        let Some(login) = github_login(&profile) else {
            return CommandReply::text(format!(
                "<@{author}> shows no GitHub account on their profile."
            ));
        };

        CommandReply::fetching(vec![
            Fetch::web(
                Method::GET,
                format!(
                    "https://api.github.com/users/{login}/repos?per_page={PAGE_SIZE}&sort=pushed"
                ),
            )
            .header("Accept", "application/vnd.github+json")
            .tagged(REPOS_TAG),
        ])
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn message() -> Value {
        json!({ "author": { "id": "7" } })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: REPOS,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(message),
        }
    }

    fn run(tag: &str, status: u16, body: Value) -> CommandReply {
        let session = Session::default();
        let message = message();

        GithubRepos.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[Fetched {
                fetch: Fetch::web(Method::GET, "https://api.github.com/x").tagged(tag),
                result: Ok(FetchResponse {
                    status,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            }],
        )
    }

    #[test]
    fn the_connected_account_is_looked_up_at_github() {
        let profile = json!({ "connected_accounts": [{ "type": "github", "name": "octo-cat" }] });

        let reply = run(PROFILE_TAG, 200, profile);

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Web {
                url: "https://api.github.com/users/octo-cat/repos?per_page=100&sort=pushed".into()
            }
        );
    }

    #[test]
    fn repositories_are_listed_by_stars_and_capped() {
        let listing: Vec<Value> = (0..20)
            .map(|stars| {
                json!({
                    "name": format!("repo{stars}"),
                    "html_url": format!("https://github.com/o/repo{stars}"),
                    "stargazers_count": stars,
                })
            })
            .collect();

        let answer = run(REPOS_TAG, 200, Value::Array(listing)).content;

        assert!(answer.starts_with(
            "**Repositories of <@7>**\n[repo19](<https://github.com/o/repo19>) · ★ 19\n[repo18]"
        ));
        assert_eq!(answer.matches("★").count(), MAX_SHOWN);
        assert!(answer.ends_with("-# 5 more"));
    }

    #[test]
    fn missing_accounts_and_refusals_say_so() {
        let odd = json!({ "connected_accounts": [{ "type": "github", "name": "a/../b" }] });

        assert_eq!(
            run(PROFILE_TAG, 200, odd).content,
            "<@7> shows no GitHub account on their profile."
        );
        assert_eq!(run(REPOS_TAG, 403, json!({})).content, RATE_LIMITED);
        assert_eq!(
            run(REPOS_TAG, 200, json!({})).content,
            "GitHub did not send the repositories."
        );
        assert_eq!(
            run(REPOS_TAG, 200, json!([])).content,
            "<@7> has no public repositories on GitHub."
        );
    }
}
