use std::sync::atomic::Ordering;

use vibecord_plugin_api::{
    HookContext, SyntheticResponse, Upload, UploadFlow, UploadRequest, Uploaded,
};

use super::PluginHost;

#[derive(Debug, PartialEq)]
pub(crate) enum UploadStep {
    Unclaimed,
    Respond(SyntheticResponse),
    Stream {
        plugin: &'static str,
        generation: u64,
        upload: Upload,
    },
}

impl PluginHost {
    pub(crate) fn upload(&self, request: &UploadRequest) -> UploadStep {
        let session = self.session.read();
        let context = HookContext::new(&session);

        for slot in self.wanting("wants_upload", |plugin| plugin.wants_upload(&request.head)) {
            let (flow, generation) = slot.call("on_upload", (UploadFlow::Ignore, 0), |plugin| {
                (
                    plugin.on_upload(context, request),
                    slot.generation.load(Ordering::Relaxed),
                )
            });

            match flow {
                UploadFlow::Ignore => {}
                UploadFlow::Respond(response) => return UploadStep::Respond(response),

                UploadFlow::Stream(upload) => {
                    return UploadStep::Stream {
                        plugin: slot.meta.id,
                        generation,
                        upload,
                    };
                }
            }
        }

        UploadStep::Unclaimed
    }

    pub(crate) fn uploaded(
        &self,
        plugin: &str,
        generation: u64,
        request: &UploadRequest,
        uploaded: &Uploaded,
    ) -> Option<SyntheticResponse> {
        let slot = self.active(plugin)?;
        let session = self.session.read();
        let context = HookContext::new(&session);

        slot.call_generation(generation, "on_uploaded", None, |plugin| {
            Some(plugin.on_uploaded(context, request, uploaded))
        })
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::{Map, json};
    use vibecord_plugin_api::{
        FetchResponse, Plugin, PluginMeta, PluginSettings, RequestHead, UPLOAD_PATH, UploadFraming,
        UploadTarget,
    };

    use super::*;
    use crate::HostedPlugin;

    static META: PluginMeta = PluginMeta {
        id: "streaming",
        name: "Streaming",
        description: "",
        authors: &[],
        enabled_by_default: true,
        required: false,
        settings: &[],
        message_commands: &[],
        chat_commands: &[],
    };

    struct Streaming;

    impl Plugin for Streaming {
        fn meta(&self) -> &'static PluginMeta {
            &META
        }

        fn wants_upload(&self, head: &RequestHead) -> bool {
            head.method == Method::PUT
        }

        fn on_upload(&mut self, _context: HookContext<'_>, request: &UploadRequest) -> UploadFlow {
            assert!(!request.head.path.ends_with("panic"));

            UploadFlow::Stream(Upload {
                method: Method::PUT,
                target: UploadTarget::Server {
                    url: "https://files.example/a".into(),
                },
                headers: Vec::new(),
                framing: UploadFraming::Raw {
                    content_type: "image/png".into(),
                },
            })
        }

        fn on_uploaded(
            &mut self,
            _context: HookContext<'_>,
            _request: &UploadRequest,
            uploaded: &Uploaded,
        ) -> SyntheticResponse {
            let status = uploaded.as_ref().unwrap().status;

            SyntheticResponse::json(status, json!({}))
        }
    }

    fn host() -> PluginHost {
        let host = PluginHost::new(vec![HostedPlugin {
            plugin: Box::new(Streaming),
            settings: PluginSettings::resolve(&[], &Map::new()).unwrap(),
            enabled: true,
        }]);

        host.set_rebuilder(|_| Some(Box::new(Streaming)), |_| None);
        host
    }

    fn request(method: Method, name: &str) -> UploadRequest {
        UploadRequest {
            head: RequestHead {
                method,
                host: "discord.com".into(),
                path: format!("{UPLOAD_PATH}{name}"),
                query: None,
            },
            content_type: None,
            length: None,
        }
    }

    fn answered() -> Uploaded {
        Ok(FetchResponse {
            status: 201,
            content_type: None,
            body: Vec::new(),
        })
    }

    #[test]
    fn a_panicking_upload_hook_claims_nothing_and_a_restart_ignores_older_uploads() {
        let host = host();
        let put = request(Method::PUT, "a");

        let UploadStep::Stream { generation, .. } = host.upload(&put) else {
            panic!("the upload was not claimed");
        };

        assert_eq!(
            host.uploaded("streaming", generation, &put, &answered())
                .unwrap()
                .status,
            201
        );
        assert_eq!(
            host.upload(&request(Method::GET, "a")),
            UploadStep::Unclaimed
        );
        assert_eq!(
            host.upload(&request(Method::PUT, "panic")),
            UploadStep::Unclaimed
        );
        assert!(
            host.uploaded("streaming", generation, &put, &answered())
                .is_none()
        );

        host.set_enabled("streaming", true).unwrap();

        assert!(
            host.uploaded("streaming", generation, &put, &answered())
                .is_none()
        );
        assert!(matches!(host.upload(&put), UploadStep::Stream { .. }));
    }
}
