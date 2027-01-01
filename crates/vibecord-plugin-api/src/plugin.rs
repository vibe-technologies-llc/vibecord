use http::HeaderMap;
use serde_json::Value;

use crate::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, Effect, Fetch, Fetched, GatewayCommand,
    Invocation, MessageCommand, MessageInvocation, Opcode, RequestHead, RestRequest, RestResponse,
    Session, SettingSpec, Snowflake, SocketEvent, SyntheticResponse, Timestamp, UploadFlow,
    UploadRequest, Uploaded, settings::PluginSettings,
};

#[derive(Clone, Copy, Debug)]
pub struct PluginMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub authors: &'static [&'static str],
    pub enabled_by_default: bool,
    pub required: bool,
    pub settings: &'static [SettingSpec],
    pub message_commands: &'static [MessageCommand],
    pub chat_commands: &'static [ChatCommand],
}

#[derive(Clone, Debug, PartialEq)]
pub enum DispatchFlow {
    Forward,
    Drop,
    Replace(Vec<Dispatch>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendFlow {
    Forward,
    Drop,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RequestFlow {
    Forward,
    Respond(SyntheticResponse),
    Fetch(Vec<Fetch>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ControlRefusal {
    #[error("the plugin has no in-client control of that name")]
    UnknownControl,
    #[error("the in-client control did not get the input it takes")]
    InvalidInput,
}

#[derive(Clone, Copy, Debug)]
pub struct HookContext<'a> {
    pub session: &'a Session,
    pub now: Timestamp,
}

impl<'a> HookContext<'a> {
    pub fn new(session: &'a Session) -> Self {
        Self {
            session,
            now: Timestamp::now(),
        }
    }
}

pub trait Plugin: Send + 'static {
    fn meta(&self) -> &'static PluginMeta;

    fn configure(&mut self, _settings: &PluginSettings) {}

    fn intercept_hosts(&self) -> Vec<String> {
        Vec::new()
    }

    fn refuses_local_rpc(&self) -> bool {
        false
    }

    fn restore(&mut self, _saved: &Value) {}

    fn syncs_saved_state(&self) -> bool {
        false
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        Vec::new()
    }

    fn wants_dispatch(&self, _name: &str) -> bool {
        false
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        DispatchFlow::Forward
    }

    fn wants_command(&self, _op: Opcode) -> bool {
        false
    }

    fn on_client_command(&mut self, _command: &GatewayCommand) {}

    fn on_command(&mut self, _context: HookContext<'_>, _command: &mut GatewayCommand) -> SendFlow {
        SendFlow::Forward
    }

    fn wants_request_target(&self, _head: &RequestHead) -> bool {
        false
    }

    fn on_request_target(&mut self, _context: HookContext<'_>, _head: &mut RequestHead) {}

    fn wants_request_headers(&self, _head: &RequestHead) -> bool {
        false
    }

    fn on_request_headers(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        _headers: &mut HeaderMap,
    ) {
    }

    fn wants_request(&self, _head: &RequestHead) -> bool {
        false
    }

    fn on_request(&mut self, _context: HookContext<'_>, _request: &mut RestRequest) -> RequestFlow {
        RequestFlow::Forward
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        _fetched: &[Fetched],
    ) -> RequestFlow {
        RequestFlow::Forward
    }

    fn wants_upload(&self, _head: &RequestHead) -> bool {
        false
    }

    fn on_upload(&mut self, _context: HookContext<'_>, _request: &UploadRequest) -> UploadFlow {
        UploadFlow::Ignore
    }

    fn on_uploaded(
        &mut self,
        _context: HookContext<'_>,
        _request: &UploadRequest,
        _uploaded: &Uploaded,
    ) -> SyntheticResponse {
        SyntheticResponse::no_content()
    }

    fn wants_response(&self, _head: &RequestHead) -> bool {
        false
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        _response: &mut RestResponse,
    ) {
    }

    fn wants_command_target(&self, _command: &str, _message: Snowflake) -> bool {
        true
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        CommandReply::default()
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::default()
    }

    fn menu_commands(&self, _message: Snowflake) -> Vec<&'static str> {
        Vec::new()
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        _fetched: &[Fetched],
    ) -> CommandReply {
        CommandReply::default()
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        _fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        Vec::new()
    }

    fn on_open_link(&mut self, _context: HookContext<'_>, _link: &mut String) {}

    fn on_control(
        &mut self,
        _context: HookContext<'_>,
        _name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        Err(ControlRefusal::UnknownControl)
    }

    fn on_timer(&mut self, _context: HookContext<'_>) {}

    fn on_socket(&mut self, _context: HookContext<'_>, _event: &SocketEvent) {}
}
