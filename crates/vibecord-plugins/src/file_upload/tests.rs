use vibecord_plugin_api::{
    FetchError, FetchResponse, PremiumType, Session, UploadFraming, UploadTarget,
};

use super::*;
use crate::{
    AnonymiseFileNames, FixFileExtensions,
    testing::{configured, context, head, notices, reconfigure, request},
};

const ATTACH: &str = "/api/v9/channels/1/attachments";
const SEND: &str = "/api/v9/channels/1/messages";

fn zipline() -> FileUpload {
    configured(
        FileUpload::default(),
        json!({ "address": "https://zip.example/", "token": "secret" }),
    )
}

fn webdav(overrides: Value) -> FileUpload {
    let mut settings = json!({
        "service": "webdav",
        "address": "https://dav.example:8443/files/me",
        "public_url": "https://pub.example/f/",
        "username": "me",
        "password": "pass",
    });

    for (key, value) in overrides.as_object().unwrap() {
        settings[key] = value.clone();
    }

    configured(FileUpload::default(), settings)
}

fn run(plugin: &mut impl Plugin, request: &mut RestRequest) -> RequestFlow {
    plugin.on_request(context(&Session::default()), request)
}

fn attach(plugin: &mut FileUpload, files: Value) -> RequestFlow {
    run(
        plugin,
        &mut request(Method::POST, ATTACH, json!({ "files": files })),
    )
}

fn slots(flow: RequestFlow) -> Vec<Value> {
    let RequestFlow::Respond(response) = flow else {
        panic!("not answered: {flow:?}");
    };

    assert_eq!(response.status, 200);

    response.body.unwrap()["attachments"]
        .as_array()
        .unwrap()
        .clone()
}

fn put(slot: &Value) -> UploadRequest {
    let path = slot["upload_url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://discord.com")
        .unwrap();

    UploadRequest {
        head: head(Method::PUT, path),
        content_type: Some("application/x-sent".into()),
        length: Some(4),
    }
}

fn start(plugin: &mut FileUpload, put: &UploadRequest) -> vibecord_plugin_api::Upload {
    assert!(plugin.wants_upload(&put.head));

    match plugin.on_upload(context(&Session::default()), put) {
        UploadFlow::Stream(upload) => upload,
        other => panic!("not streamed: {other:?}"),
    }
}

fn finish(
    plugin: &mut FileUpload,
    put: &UploadRequest,
    status: u16,
    body: Value,
) -> SyntheticResponse {
    let answer = Ok(FetchResponse {
        status,
        content_type: None,
        body: body.to_string().into_bytes(),
    });

    plugin.on_uploaded(context(&Session::default()), put, &answer)
}

fn uploaded(plugin: &mut FileUpload, filename: &str, link: &str) -> Value {
    let slot = slots(attach(
        plugin,
        json!([{ "id": "0", "filename": filename, "file_size": 4 }]),
    ))
    .remove(0);
    let put = put(&slot);

    start(plugin, &put);

    let answer = finish(plugin, &put, 200, json!({ "files": [{ "url": link }] }));

    assert_eq!(answer.status, 200);

    json!({ "id": "0", "filename": filename, "uploaded_filename": slot["upload_filename"] })
}

fn send(plugin: &mut FileUpload, body: Value) -> (RequestFlow, Value) {
    let mut sent = request(Method::POST, SEND, body);

    let flow = run(plugin, &mut sent);

    (flow, sent.body.unwrap())
}

fn refused(flow: &RequestFlow) -> bool {
    matches!(flow, RequestFlow::Respond(response) if response.status == 400)
}

#[test]
fn an_attached_file_is_answered_here_and_sent_as_its_link() {
    let mut plugin = zipline();

    let flow = attach(
        &mut plugin,
        json!([{ "id": "7", "filename": "tax return.PDF", "file_size": 4 }]),
    );
    let slot = slots(flow).remove(0);
    let put = put(&slot);
    let upload = start(&mut plugin, &put);

    let UploadFraming::FilePart {
        field,
        filename,
        content_type,
    } = &upload.framing
    else {
        panic!("not a form: {upload:?}");
    };

    assert_eq!(slot["id"], json!("7"));
    assert_eq!(
        upload.target,
        UploadTarget::Server {
            url: "https://zip.example/api/upload".into()
        }
    );
    assert_eq!(
        upload.headers,
        [("Authorization".to_owned(), "secret".to_owned())]
    );
    assert_eq!((*field, content_type.as_str()), ("file", "application/pdf"));
    assert_eq!(filename.len(), 36);
    assert!(filename.ends_with(".pdf") && !filename.contains("tax"));
    assert!(!put.head.path.contains(&filename[..32]));

    let link = "https://zip.example/u/x.pdf";

    finish(
        &mut plugin,
        &put,
        200,
        json!({ "files": [{ "id": "a", "url": link }] }),
    );

    let (flow, body) = send(
        &mut plugin,
        json!({
            "content": "look",
            "nonce": "1",
            "attachments": [{ "id": "0", "filename": "tax return.PDF", "uploaded_filename": slot["upload_filename"] }],
        }),
    );

    assert_eq!(flow, RequestFlow::Forward);
    assert_eq!(
        body,
        json!({ "content": format!("look\n{link}"), "nonce": "1" })
    );
}

#[test]
fn files_of_discords_own_stay_beside_the_links_and_spoilers_stay_hidden() {
    let mut plugin = zipline();

    let first = uploaded(&mut plugin, "a.png", "https://zip.example/a.png");
    let hidden = uploaded(&mut plugin, "SPOILER_b.png", "https://zip.example/b.png");
    let discords = json!({ "id": "1", "filename": "c.png", "uploaded_filename": "5e1d0a/c.png" });

    let (flow, body) = send(
        &mut plugin,
        json!({ "attachments": [first, discords, hidden] }),
    );

    assert_eq!(flow, RequestFlow::Forward);
    assert_eq!(body["attachments"], json!([discords]));
    assert_eq!(
        body["content"],
        json!("https://zip.example/a.png\n||https://zip.example/b.png||")
    );
}

#[test]
fn a_voice_message_becomes_a_plain_message_with_a_link() {
    let mut plugin = zipline();

    let voice = uploaded(
        &mut plugin,
        "voice-message.ogg",
        "https://zip.example/v.ogg",
    );

    let (_, body) = send(
        &mut plugin,
        json!({ "flags": VOICE_MESSAGE_FLAG | 4096, "attachments": [voice] }),
    );

    assert_eq!(body["flags"], json!(4096));
}

#[test]
fn sends_without_files_of_ours_are_left_alone() {
    let mut plugin = zipline();

    for body in [
        json!(null),
        json!({ "content": "hi" }),
        json!({ "content": "hi", "attachments": 3 }),
        json!({ "attachments": [1, { "uploaded_filename": 2 }] }),
        json!({ "attachments": [{ "filename": "c.png", "uploaded_filename": "5e/c.png" }] }),
    ] {
        assert_eq!(
            send(&mut plugin, body.clone()),
            (RequestFlow::Forward, body)
        );
    }
}

#[test]
fn unknown_and_unfinished_uploads_stop_the_message() {
    let mut plugin = zipline();

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
    let waiting = json!({ "attachments": [{ "uploaded_filename": slot["upload_filename"] }] });

    for body in [
        waiting.clone(),
        json!({ "attachments": [{ "uploaded_filename": "vibecord/unknown/a.png" }] }),
    ] {
        assert!(refused(&send(&mut plugin, body).0));
        assert_eq!(notices(&mut plugin).len(), 1);
    }

    start(&mut plugin, &put(&slot));

    assert!(refused(&send(&mut plugin, waiting).0));
}

#[test]
fn a_message_the_links_make_too_long_is_refused() {
    let mut plugin = zipline();
    let link = "https://zip.example/a.png";

    let file = uploaded(&mut plugin, "a.png", link);
    let fits = "x".repeat(2000 - link.len() - 1);
    let body = |content: String| json!({ "content": content, "attachments": [file] });

    assert_eq!(
        send(&mut plugin, body(fits.clone())).0,
        RequestFlow::Forward
    );
    assert!(refused(&send(&mut plugin, body(format!("{fits}x"))).0));

    let nitro = Session {
        premium: PremiumType::Nitro,
        ..Session::default()
    };
    let mut longer = request(Method::POST, SEND, body(format!("{fits}x")));

    assert_eq!(
        plugin.on_request(context(&nitro), &mut longer),
        RequestFlow::Forward
    );
}

#[test]
fn a_failed_upload_is_told_once_and_can_be_tried_again() {
    let mut plugin = zipline();

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
    let put = put(&slot);
    let body = json!({ "attachments": [{ "uploaded_filename": slot["upload_filename"] }] });

    start(&mut plugin, &put);

    assert_eq!(finish(&mut plugin, &put, 401, json!({})).status, 502);
    assert_eq!(
        notices(&mut plugin)[0].body,
        "zip.example refused the file with HTTP 401"
    );
    assert!(refused(&send(&mut plugin, body.clone()).0));

    notices(&mut plugin);
    start(&mut plugin, &put);

    let error = Err(FetchError::Connect {
        host: "zip.example".into(),
    }
    .into());
    let answer = plugin.on_uploaded(context(&Session::default()), &put, &error);

    assert_eq!(answer.status, 502);
    assert!(notices(&mut plugin).is_empty());

    start(&mut plugin, &put);
    finish(
        &mut plugin,
        &put,
        200,
        json!({ "files": ["https://zip.example/old.png"] }),
    );

    assert_eq!(
        send(&mut plugin, body).1["content"],
        json!("https://zip.example/old.png")
    );
}

#[test]
fn an_answer_without_a_usable_link_is_a_failure() {
    for body in [
        json!({}),
        json!({ "files": [] }),
        json!({ "files": [{ "url": "javascript:alert(1)" }] }),
        json!({ "files": [{ "url": "https://zip.example/a b" }] }),
        json!({ "files": [{ "url": "https://" }] }),
    ] {
        let mut plugin = zipline();

        let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
        let put = put(&slot);

        start(&mut plugin, &put);

        assert_eq!(finish(&mut plugin, &put, 200, body).status, 502);
    }
}

#[test]
fn a_client_that_goes_away_leaves_the_file_unsent_without_a_notice() {
    let mut plugin = zipline();

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
    let put = put(&slot);

    start(&mut plugin, &put);
    plugin.on_uploaded(
        context(&Session::default()),
        &put,
        &Err(UploadError::ClientGone),
    );

    assert!(notices(&mut plugin).is_empty());
    assert!(refused(
        &send(
            &mut plugin,
            json!({ "attachments": [{ "uploaded_filename": slot["upload_filename"] }] })
        )
        .0
    ));
}

#[test]
fn only_files_over_the_threshold_are_taken_and_a_mixed_request_is_split() {
    let mut plugin = webdav(json!({ "only_over_mb": 1 }));
    let small = json!({ "id": "0", "filename": "small.png", "file_size": 1024 * 1024 });
    let large = json!({ "id": "1", "filename": "large.png", "file_size": 1024 * 1024 + 1 });
    let last = json!({ "id": "2", "filename": "last.png", "file_size": 3 });

    assert_eq!(attach(&mut plugin, json!([small])), RequestFlow::Forward);
    assert_eq!(slots(attach(&mut plugin, json!([large]))).len(), 1);

    let mut mixed = request(
        Method::POST,
        ATTACH,
        json!({ "files": [small, large, last] }),
    );

    let RequestFlow::Fetch(mut fetches) = run(&mut plugin, &mut mixed) else {
        panic!("the rest was not asked for");
    };
    let fetch = fetches.remove(0);

    assert!(fetches.is_empty());
    assert_eq!(fetch.body, Some(json!({ "files": [small, last] })));
    assert_eq!(mixed.body, fetch.body);

    let fetched = Fetched {
        fetch,
        result: Ok(FetchResponse {
            status: 200,
            content_type: None,
            body: json!({ "attachments": [{ "id": 0 }, { "id": 2 }] })
                .to_string()
                .into_bytes(),
        }),
    };
    let answered = slots(plugin.on_request_fetched(
        context(&Session::default()),
        &mut mixed,
        std::slice::from_ref(&fetched),
    ));

    assert_eq!(answered[0], json!({ "id": 0 }));
    assert_eq!(answered[1]["id"], json!("1"));
    assert!(
        answered[1]["upload_url"]
            .as_str()
            .unwrap()
            .contains(UPLOAD_PATH)
    );
    assert_eq!(answered[2], json!({ "id": 2 }));

    let refusal = Fetched {
        result: Ok(FetchResponse {
            status: 413,
            content_type: None,
            body: b"{\"code\":40005}".to_vec(),
        }),
        ..fetched
    };
    let flow = plugin.on_request_fetched(context(&Session::default()), &mut mixed, &[refusal]);

    assert_eq!(
        flow,
        RequestFlow::Respond(SyntheticResponse::json(413, json!({ "code": 40005 })))
    );
}

#[test]
fn an_upload_it_cannot_read_never_reaches_discord_when_every_file_is_taken() {
    let mut every = zipline();
    let mut large = webdav(json!({ "only_over_mb": 1 }));

    for body in [json!(null), json!({ "files": 3 }), json!({ "files": [1] })] {
        let flow = run(&mut every, &mut request(Method::POST, ATTACH, body.clone()));

        assert!(refused(&flow));
        assert_eq!(
            run(&mut large, &mut request(Method::POST, ATTACH, body)),
            RequestFlow::Forward
        );
    }
}

#[test]
fn incomplete_settings_leave_uploads_alone() {
    for settings in [
        json!({}),
        json!({ "address": "https://zip.example" }),
        json!({ "address": "https://user@zip.example", "token": "a" }),
        json!({ "address": "https://zip.example:0", "token": "a" }),
        json!({ "address": "https://zip.example/?a", "token": "a" }),
        json!({ "service": "nest" }),
        json!({ "service": "webdav", "address": "https://dav.example" }),
        json!({ "service": "s3", "address": "https://s3.example", "bucket": "b", "access_key": "a", "secret_key": "s" }),
        json!({ "service": "s3", "address": "https://s3.example", "bucket": "a/b", "access_key": "a", "secret_key": "s", "public_url": "https://p.example" }),
    ] {
        let plugin = configured(FileUpload::default(), settings.clone());

        assert!(
            !plugin.wants_request(&head(Method::POST, ATTACH)),
            "{settings}"
        );
        assert!(plugin.wants_request(&head(Method::POST, SEND)));
    }
}

#[test]
fn a_change_of_service_mid_upload_keeps_the_link_where_the_file_went() {
    let mut plugin = webdav(json!({}));

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
    let put = put(&slot);
    let upload = start(&mut plugin, &put);

    reconfigure(&mut plugin, json!({}));

    assert_eq!(finish(&mut plugin, &put, 201, json!(null)).status, 200);

    let UploadTarget::Server { url } = upload.target else {
        panic!("not a server");
    };
    let stored = url.rsplit_once('/').unwrap().1;
    let (_, body) = send(
        &mut plugin,
        json!({ "attachments": [{ "uploaded_filename": slot["upload_filename"] }] }),
    );

    assert_eq!(
        body["content"],
        json!(format!("https://pub.example/f/{stored}"))
    );

    let UploadFlow::Respond(refusal) = plugin.on_upload(context(&Session::default()), &put) else {
        panic!("streamed without a service");
    };

    assert_eq!(refusal.status, 502);
}

#[test]
fn webdav_puts_the_bare_file_with_its_login() {
    let mut plugin = webdav(json!({}));

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.odd" }]))).remove(0);
    let upload = start(&mut plugin, &put(&slot));

    let UploadTarget::Server { url } = &upload.target else {
        panic!("not a server");
    };

    assert_eq!(upload.method, Method::PUT);
    assert!(url.starts_with("https://dav.example:8443/files/me/") && url.ends_with(".odd"));
    assert_eq!(
        upload.headers,
        [("Authorization".to_owned(), "Basic bWU6cGFzcw==".to_owned())]
    );
    assert_eq!(
        upload.framing,
        UploadFraming::Raw {
            content_type: "application/x-sent".into()
        }
    );
}

#[test]
fn s3_puts_a_signed_object_on_this_machine_too() {
    let mut plugin = configured(
        FileUpload::default(),
        json!({
            "service": "s3",
            "address": "http://127.0.0.1:9000",
            "bucket": "files",
            "region": "",
            "access_key": "AKID",
            "secret_key": "key",
            "public_url": "https://pub.example",
        }),
    );

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
    let put = put(&slot);
    let upload = start(&mut plugin, &put);
    let header = |name: &str| {
        upload
            .headers
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, value)| value.as_str())
            .unwrap()
    };

    let UploadTarget::Loopback { url } = &upload.target else {
        panic!("not on this machine");
    };

    assert!(url.starts_with("http://127.0.0.1:9000/files/"));
    assert_eq!(header("x-amz-content-sha256"), "UNSIGNED-PAYLOAD");
    assert_eq!(header("x-amz-date"), "20251210T205320Z");
    assert!(header("Authorization").starts_with(
        "AWS4-HMAC-SHA256 Credential=AKID/20251210/us-east-1/s3/aws4_request,SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date,Signature="
    ));
    assert_eq!(finish(&mut plugin, &put, 200, json!(null)).status, 200);
}

#[test]
fn nest_answers_with_its_file_url() {
    let mut plugin = configured(
        FileUpload::default(),
        json!({ "service": "nest", "token": "key" }),
    );

    let slot = slots(attach(&mut plugin, json!([{ "filename": "a.png" }]))).remove(0);
    let put = put(&slot);
    let upload = start(&mut plugin, &put);

    assert_eq!(
        upload.target,
        UploadTarget::Server {
            url: "https://nest.rip/api/files/upload".into()
        }
    );
    assert_eq!(
        finish(
            &mut plugin,
            &put,
            200,
            json!({ "fileURL": "https://nest.rip/abc" })
        )
        .status,
        200
    );
}

#[test]
fn names_the_other_plugins_give_reach_the_host_only_as_an_extension() {
    let mut anonymise = configured(
        AnonymiseFileNames::default(),
        json!({ "spoiler_all": true }),
    );
    let mut fix = FixFileExtensions;
    let mut plugin = webdav(json!({}));
    let mut attached = request(
        Method::POST,
        ATTACH,
        json!({ "files": [{ "id": "0", "filename": "holiday.mkv", "file_size": 4 }] }),
    );

    run(&mut anonymise, &mut attached);
    run(&mut fix, &mut attached);

    let slot = slots(run(&mut plugin, &mut attached)).remove(0);
    let put = put(&slot);
    let upload = start(&mut plugin, &put);

    let UploadTarget::Server { url } = upload.target else {
        panic!("not a server");
    };

    assert!(url.ends_with(".mp4") && !url.contains("holiday"));
    assert!(!slot.to_string().contains("holiday"));

    finish(&mut plugin, &put, 201, json!(null));

    let mut sent = request(
        Method::POST,
        SEND,
        json!({ "content": "", "attachments": [{ "id": "0", "filename": "holiday.mkv", "uploaded_filename": slot["upload_filename"] }] }),
    );

    run(&mut anonymise, &mut sent);
    run(&mut fix, &mut sent);

    let named = sent.body.as_ref().unwrap()["attachments"][0]["filename"].clone();
    let issued = slot["upload_filename"].as_str().unwrap();

    assert!(issued.ends_with(named.as_str().unwrap()));

    run(&mut plugin, &mut sent);

    let stored = url.rsplit_once('/').unwrap().1;

    assert_eq!(
        sent.body.unwrap(),
        json!({ "content": format!("||https://pub.example/f/{stored}||") })
    );
}

#[test]
fn it_runs_after_every_plugin_that_renames_files_or_changes_the_text() {
    let ids: Vec<_> = crate::builtin(&vibecord_surface::Surface::default())
        .iter()
        .map(|plugin| {
            (
                plugin.meta().id,
                plugin.wants_request(&head(Method::POST, SEND)),
            )
        })
        .collect();
    let last = ids.iter().rev().find(|(_, wants)| *wants).unwrap();

    assert_eq!(last.0, "file-upload");
}
