use serde_json::json;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingKind, SettingSpec, SyntheticResponse,
};

const SENTRY_DOMAIN: &str = "sentry.io";
const TELEMETRY_ROUTES: &[&str] = &["science", "metrics", "track"];

static META: PluginMeta = PluginMeta {
    id: "no-track",
    name: "NoTrack",
    description: "Answers analytics, metrics and crash-report uploads locally so they never leave the machine.",
    authors: &["vibecord"],
    enabled_by_default: true,
    settings: &[SettingSpec {
        key: "block_crash_reports",
        description: "Also swallow Sentry crash and error reports.",
        kind: SettingKind::Bool { default: true },
    }],
};

#[derive(Default)]
pub struct NoTrack {
    block_crash_reports: bool,
}

impl NoTrack {
    fn is_sentry(head: &RequestHead) -> bool {
        head.host_is_or_under(SENTRY_DOMAIN)
    }

    fn is_telemetry(head: &RequestHead) -> bool {
        head.route_segments()
            .and_then(|segments| segments.first().copied())
            .is_some_and(|first| TELEMETRY_ROUTES.contains(&first))
    }
}

impl Plugin for NoTrack {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.block_crash_reports = settings.bool("block_crash_reports");
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        Self::is_telemetry(head) || (self.block_crash_reports && Self::is_sentry(head))
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if Self::is_sentry(&request.head) {
            return RequestFlow::Respond(SyntheticResponse::json(200, json!({})));
        }

        RequestFlow::Respond(SyntheticResponse::no_content())
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;

    use super::*;
    use crate::testing::{configured, head};

    #[test]
    fn claims_telemetry_and_sentry() {
        let plugin = configured(NoTrack::default(), json!({}));
        let mut sentry = head(Method::POST, "/api/4512273212899328/envelope/");

        sentry.host = "o64374.ingest.us.sentry.io".into();

        assert!(plugin.wants_request(&head(Method::POST, "/api/v9/science")));
        assert!(plugin.wants_request(&head(Method::POST, "/api/v9/metrics/v2")));
        assert!(plugin.wants_request(&sentry));
        assert!(!plugin.wants_request(&head(Method::GET, "/api/v9/users/@me")));
    }

    #[test]
    fn crash_reports_can_be_allowed() {
        let plugin = configured(NoTrack::default(), json!({ "block_crash_reports": false }));
        let mut sentry = head(Method::POST, "/api/1/envelope/");

        sentry.host = "o1.ingest.sentry.io".into();

        assert!(!plugin.wants_request(&sentry));
    }
}
