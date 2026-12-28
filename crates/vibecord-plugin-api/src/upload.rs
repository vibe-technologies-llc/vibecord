use http::Method;

use crate::{FetchError, FetchResponse, RequestHead, SyntheticResponse};

pub const UPLOAD_PATH: &str = "/.vibecord/uploads/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRequest {
    pub head: RequestHead,
    pub content_type: Option<String>,
    pub length: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadTarget {
    Server { url: String },
    Loopback { url: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadFraming {
    Raw {
        content_type: String,
    },
    FilePart {
        field: &'static str,
        filename: String,
        content_type: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    pub method: Method,
    pub target: UploadTarget,
    pub headers: Vec<(String, String)>,
    pub framing: UploadFraming,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UploadFlow {
    Ignore,
    Respond(SyntheticResponse),
    Stream(Upload),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UploadError {
    #[error(transparent)]
    Request(#[from] FetchError),
    #[error("the file stopped moving to {host}")]
    Stalled { host: String },
    #[error("{host} answered before it had the whole file")]
    AnsweredEarly { host: String },
    #[error("Discord stopped sending the file")]
    ClientGone,
}

pub type Uploaded = Result<FetchResponse, UploadError>;
