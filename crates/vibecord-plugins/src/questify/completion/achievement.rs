use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{Fetch, Fetched, Snowflake, Timestamp, percent_decode};

use super::{Entry, Phase, Step, number_value};
use crate::{encoding::percent_encode, questify::Questify};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AchievementStep {
    CheckGrant,
    Authorize,
    Ticket,
    DiscordSaysAuthorize,
    DiscordSaysProgress,
    CleanupCheckGrant,
    CleanupDelete { grant_id: String },
    Done,
}

impl AchievementStep {
    fn is_cleanup(&self) -> bool {
        matches!(
            self,
            Self::CleanupCheckGrant | Self::CleanupDelete { .. } | Self::Done
        )
    }
}

#[derive(Clone, Debug)]
pub(super) struct Achievement {
    pub(super) app_id: Snowflake,
    pub(super) had_grant: bool,
    pub(super) auth_code: Option<String>,
    pub(super) referrer: Option<String>,
    pub(super) token: Option<String>,
    pub(super) outcome: bool,
    pub(super) step: AchievementStep,
}

pub(super) fn drive_achievement(
    id: Snowflake,
    target: f64,
    waiting: &mut bool,
    ach: &mut Achievement,
) -> Step {
    if *waiting {
        return Step::Idle;
    }

    let quest_id = id.to_string();
    let app_id = ach.app_id.to_string();
    let step = match &ach.step {
        AchievementStep::CheckGrant | AchievementStep::CleanupCheckGrant => {
            let suffix = if ach.step == AchievementStep::CheckGrant {
                "tokens"
            } else {
                "cleanup-tokens"
            };

            Fetch::discord(Method::GET, "/oauth2/tokens").tagged(format!("ach:{id}:{suffix}"))
        }
        AchievementStep::Authorize => {
            let scope = percent_encode("identify applications.entitlements");
            let route = format!(
                "/oauth2/authorize?client_id={app_id}&response_type=code&scope={scope}&state="
            );

            Fetch::discord(Method::POST, route)
                .json(json!({ "authorize": true }))
                .tagged(format!("ach:{id}:authorize"))
        }
        AchievementStep::Ticket => Fetch::discord(
            Method::POST,
            format!("/applications/{app_id}/proxy-tickets"),
        )
        .json(json!({}))
        .tagged(format!("ach:{id}:ticket")),
        AchievementStep::DiscordSaysAuthorize => {
            let Some(code) = ach.auth_code.as_deref() else {
                return Step::Finish(false);
            };
            let Some(referrer) = ach.referrer.as_deref() else {
                return Step::Finish(false);
            };

            Fetch::web(
                Method::POST,
                format!("https://{app_id}.discordsays.com/.proxy/acf/authorize"),
            )
            .json(json!({ "code": code }))
            .header("X-Auth-Token", "")
            .header("X-Discord-Quest-ID", quest_id)
            .header("Referer", referrer)
            .without_redirects()
            .tagged(format!("ach:{id}:dsauth"))
        }
        AchievementStep::DiscordSaysProgress => {
            let Some(token) = ach.token.as_deref() else {
                return Step::Finish(false);
            };
            let Some(referrer) = ach.referrer.as_deref() else {
                return Step::Finish(false);
            };
            Fetch::web(
                Method::POST,
                format!("https://{app_id}.discordsays.com/.proxy/acf/quest/progress"),
            )
            .json(json!({
                "progress": number_value(target),
                "quest_id": quest_id,
            }))
            .header("X-Auth-Token", token)
            .header("X-Discord-Quest-ID", quest_id)
            .header("Referer", referrer)
            .without_redirects()
            .tagged(format!("ach:{id}:dsprogress"))
        }
        AchievementStep::CleanupDelete { grant_id } => {
            Fetch::discord(Method::DELETE, format!("/oauth2/tokens/{grant_id}"))
                .tagged(format!("ach:{id}:cleanup-delete"))
        }
        AchievementStep::Done => return Step::Finish(ach.outcome),
    };

    *waiting = true;

    Step::Send(Box::new(step))
}

pub(super) fn achievement_fail(ach: &mut Achievement) -> Option<bool> {
    ach.outcome = false;

    if ach.auth_code.is_some() && !ach.had_grant {
        ach.step = AchievementStep::CleanupCheckGrant;
        None
    } else {
        ach.step = AchievementStep::Done;
        Some(false)
    }
}

pub(super) fn grant_id_from_body(body: &Value, app_id: Snowflake) -> Result<Option<String>, ()> {
    let grants = body.as_array().ok_or(())?;
    let app_id = app_id.to_string();
    let mut found = None;

    for grant in grants {
        let id = grant
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(())?;
        let application = grant
            .pointer("/application/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(())?;

        if application == app_id {
            found = Some(id.to_owned());
        }
    }

    Ok(found)
}

pub(super) fn auth_code_from_location(location: &str) -> Option<String> {
    let query = location.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);

    query
        .split('&')
        .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
        .find(|(key, _)| percent_decode(key) == "code")
        .map(|(_, value)| percent_decode(value))
        .filter(|value| !value.is_empty())
}

impl Questify {
    pub(super) fn achievement_on_fetch(
        &mut self,
        id: Snowflake,
        fetched: &Fetched,
        now: Timestamp,
    ) {
        let success = fetched
            .response()
            .is_some_and(|response| response.is_success());
        let body = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json());
        let mut finish = None;

        let Some(entry) = self.completion.entries.get_mut(&id) else {
            return;
        };

        entry.waiting = false;

        let Entry {
            phase, stopping, ..
        } = entry;
        let stopping = *stopping;
        let Phase::Achievement(ach) = phase else {
            return;
        };

        match ach.step.clone() {
            AchievementStep::CheckGrant => {
                if success {
                    match body
                        .as_ref()
                        .map(|body| grant_id_from_body(body, ach.app_id))
                    {
                        Some(Ok(Some(grant))) => {
                            ach.had_grant = !grant.is_empty();
                            ach.step = AchievementStep::Authorize;
                        }
                        Some(Ok(None)) => {
                            ach.had_grant = false;
                            ach.step = AchievementStep::Authorize;
                        }
                        _ => {
                            ach.outcome = false;
                            ach.step = AchievementStep::Done;
                        }
                    }
                } else {
                    ach.outcome = false;
                    ach.step = AchievementStep::Done;
                }
            }
            AchievementStep::Authorize => {
                let code = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| body.get("location"))
                            .and_then(Value::as_str)
                            .and_then(auth_code_from_location)
                    })
                    .flatten();

                if let Some(code) = code {
                    ach.auth_code = Some(code);
                    ach.step = AchievementStep::Ticket;
                } else {
                    ach.outcome = false;
                    ach.step = AchievementStep::Done;
                }
            }
            AchievementStep::Ticket => {
                let ticket = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| body.get("ticket"))
                            .and_then(Value::as_str)
                            .filter(|ticket| !ticket.is_empty())
                    })
                    .flatten();

                if let Some(ticket) = ticket {
                    let referrer = format!(
                        "https://{}.discordsays.com/?instance_id=example-cl-instance&platform=desktop&discord_proxy_ticket={}",
                        ach.app_id,
                        percent_encode(ticket)
                    );

                    ach.referrer = Some(referrer);
                    ach.step = AchievementStep::DiscordSaysAuthorize;
                } else {
                    finish = achievement_fail(ach);
                }
            }
            AchievementStep::DiscordSaysAuthorize => {
                let token = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| body.get("token"))
                            .and_then(Value::as_str)
                            .filter(|token| !token.is_empty())
                    })
                    .flatten();

                if let Some(token) = token {
                    ach.token = Some(token.to_owned());
                    ach.step = AchievementStep::DiscordSaysProgress;
                } else {
                    finish = achievement_fail(ach);
                }
            }
            AchievementStep::DiscordSaysProgress => {
                let ok = success
                    && body
                        .as_ref()
                        .and_then(|body| body.get("status"))
                        .and_then(Value::as_str)
                        == Some("ok");

                if ok {
                    ach.outcome = true;
                    ach.step = if ach.auth_code.is_some() && !ach.had_grant {
                        AchievementStep::CleanupCheckGrant
                    } else {
                        AchievementStep::Done
                    };

                    if ach.step == AchievementStep::Done {
                        finish = Some(true);
                    }
                } else {
                    finish = achievement_fail(ach);
                }
            }
            AchievementStep::CleanupCheckGrant => {
                let grant = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| grant_id_from_body(body, ach.app_id).ok())
                            .flatten()
                    })
                    .flatten();

                if let Some(grant_id) = grant {
                    ach.step = AchievementStep::CleanupDelete { grant_id };
                } else {
                    ach.step = AchievementStep::Done;
                    finish = Some(ach.outcome);
                }
            }
            AchievementStep::CleanupDelete { .. } => {
                ach.step = AchievementStep::Done;
                finish = Some(ach.outcome);
            }
            AchievementStep::Done => {
                finish = Some(ach.outcome);
            }
        }

        if stopping && finish.is_none() && !ach.step.is_cleanup() {
            finish = achievement_fail(ach);
        }

        if let Some(success) = finish {
            self.finish_entry(id, success, now);
        }
    }
}
