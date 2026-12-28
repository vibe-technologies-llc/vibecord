use std::fs;

use vibecord_proxy::{About, CertificateAuthority, PluginHost, Proxy, Resolver, Upstream};
use vibecord_surface::Surface;
use webview2_com::ExecuteScriptCompletedHandler;

use super::*;
use crate::{config::Config, settings_file::ConfigFileSettings};

#[test]
fn the_panel_fits_the_parent_at_multiple_display_scales() {
    for dpi in [96, 120, 144, 192] {
        for (width, height) in [(640, 480), (1440, 960), (2560, 1440)] {
            let open = bounds(width, height, dpi, true, false);
            let pill = bounds(width, height, dpi, false, false);
            let timer = bounds(width, height, dpi, false, true);

            for rect in [open, pill, timer] {
                assert!(rect.left >= 0 && rect.top >= 0);
                assert!(rect.right <= width && rect.bottom <= height);
            }

            assert!(timer.right - timer.left > pill.right - pill.left);
            assert!((width - open.left - open.right).abs() <= 1);
            assert!((height - open.top - open.bottom).abs() <= 1);
        }
    }
}

async fn fixture(folder: &Path) -> Control {
    let path = folder.join("config.toml");
    let surface = Surface::default();
    let config = Config::load(&path).unwrap();

    let plugins = config
        .hosted_plugins(vibecord_plugins::builtin(&surface))
        .unwrap();
    let host = PluginHost::new(plugins);

    let proxy = Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap(),
        Upstream::public(Resolver::System),
        host,
        Box::new(ConfigFileSettings::new(path.clone())),
        surface,
    )
    .await
    .unwrap();

    proxy.control(
        About {
            inject: true,
            version: "test".into(),
            config_file: path,
            data_dir: folder.to_owned(),
            sync: std::sync::Arc::new(vibecord_proxy::NoSync),
        },
        std::sync::Arc::new(vibecord_proxy::NoUpdates),
    )
}

#[tokio::test]
async fn plugin_changes_reach_the_running_host_and_survive_a_restart() {
    let folder = std::env::temp_dir().join(format!("vibecord-panel-{}", std::process::id()));

    fs::create_dir(&folder).unwrap();

    let control = fixture(&folder).await;

    for event in [
        Event::SetEnabled {
            plugin: "call-timer".into(),
            enabled: true,
        },
        Event::SetValue {
            plugin: "call-timer".into(),
            key: "seconds".into(),
            value: json!(false),
        },
    ] {
        assert_eq!(handle(&control, event).unwrap()["notice"], "Saved");
    }

    for host in [control, fixture(&folder).await] {
        let Response::Plugins { plugins } = host.request(Request::List) else {
            panic!("missing plugin list");
        };
        let timer = plugins.iter().find(|item| item.id == "call-timer").unwrap();

        assert!(timer.enabled);
        assert_eq!(timer.settings[0].value, false);
    }

    fs::remove_dir_all(folder).unwrap();
}

fn eval(view: &ICoreWebView2, script: &str) -> Value {
    let (tx, rx) = mpsc::channel();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |result, text| {
        result?;

        let _ = tx.send(text);
        Ok(())
    }));

    unsafe { view.ExecuteScript(&HSTRING::from(script), &handler) }.unwrap();

    let result = wait_with_pump(rx).unwrap();

    serde_json::from_str(&result).unwrap()
}

fn event(messages: &Receiver<Event>) -> Event {
    let end = Instant::now() + Duration::from_secs(8);

    loop {
        if let Ok(event) = messages.try_recv() {
            return event;
        }

        assert!(Instant::now() < end && pump(8), "panel event timed out");
    }
}

struct BrowserProfile(std::path::PathBuf);

impl Drop for BrowserProfile {
    fn drop(&mut self) {
        for _ in 0..40 {
            match fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }

        eprintln!(
            "Could not clean up the test profile in {}",
            self.0.display()
        );
    }
}

#[tokio::test]
#[ignore = "requires a Windows desktop and the WebView2 Runtime"]
async fn desktop_panel_loads_and_edits_settings() {
    let folder = std::env::temp_dir().join(format!(
        "vibecord-webview-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_millisecond()
    ));

    fs::create_dir(&folder).unwrap();

    let _profile = BrowserProfile(folder.clone());
    let control = fixture(&folder).await;

    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };

    let _apartment = Apartment;
    let host = PanelWindow(
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("vibecord test"),
                WS_POPUP,
                -5000,
                -5000,
                1145,
                886,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap(),
    );
    let frame = Frame {
        width: 1145,
        height: 886,
        dpi: 96,
        header: Some(49),
    };

    frame.apply(host.0).unwrap();

    unsafe {
        use windows::Win32::Graphics::Gdi::{CreateRectRgn, GetWindowRgn, PtInRegion};

        let region = CreateRectRgn(0, 0, 0, 0);

        GetWindowRgn(host.0, region);

        assert!(PtInRegion(region, 1, 1).as_bool());
        assert!(!PtInRegion(region, 1120, 25).as_bool());
        assert!(PtInRegion(region, 1120, 60).as_bool());

        let _ = DeleteObject(region.into());
    }

    let env = environment(&folder.join("browser")).unwrap();
    let controller = create(&env, host.0).unwrap();
    let view = unsafe { controller.0.CoreWebView2().unwrap() };

    unsafe {
        controller
            .0
            .SetBounds(RECT {
                right: frame.width,
                bottom: frame.height,
                ..Default::default()
            })
            .unwrap();
        controller.0.SetIsVisible(true).unwrap();
    }

    let messages = load(&view).unwrap();

    assert!(matches!(event(&messages), Event::Ready));

    let Response::Plugins { plugins } = control.request(Request::List) else {
        panic!("missing plugin list");
    };

    send(&view, &frame.message()).unwrap();
    send(&view, &json!({ "plugins": plugins })).unwrap();
    send(&view, &json!({ "open": true })).unwrap();
    eval(&view, "document.readyState");

    assert_eq!(
        eval(
            &view,
            "document.getElementById('close').getClientRects().length"
        ),
        0
    );
    assert_eq!(
        eval(&view, "document.querySelector('header').offsetHeight"),
        49
    );
    assert_eq!(
        eval(
            &view,
            "innerWidth < 732 || document.getElementById('grid').offsetWidth === 696"
        ),
        true
    );
    assert_eq!(
        eval(
            &view,
            "document.getElementById('browse').scrollWidth <= innerWidth"
        ),
        true
    );

    assert_eq!(
        eval(&view, "document.querySelectorAll('article').length"),
        plugins.len()
    );
    assert_eq!(
        eval(
            &view,
            r#"
        const browseList = document.getElementById('browse')
        browseList.scrollTop = 500
        document.querySelectorAll('article button')[4].click()
        document.getElementById('back').click()
        browseList.scrollTop
    "#
        ),
        500
    );
    assert_eq!(
        eval(
            &view,
            r#"
        const search = document.getElementById('search')
        search.value = 'call timer'
        search.dispatchEvent(new Event('input'))
        document.querySelectorAll('article').length
    "#
        ),
        1
    );

    eval(&view, "document.querySelector('article input').click()");

    let change = event(&messages);

    assert!(
        matches!(&change, Event::SetEnabled { plugin, enabled: true } if plugin == "call-timer")
    );
    assert_eq!(handle(&control, change).unwrap()["notice"], "Saved");

    eval(&view, "document.querySelector('article button').click()");
    eval(
        &view,
        "document.querySelector('#details input[aria-label=Seconds]').click()",
    );

    let change = event(&messages);

    assert!(
        matches!(&change, Event::SetValue { key, value, .. } if key == "seconds" && value == false)
    );
    assert_eq!(handle(&control, change).unwrap()["notice"], "Saved");

    eval(&view, "document.getElementById('back').click()");

    assert_eq!(
        eval(&view, "document.activeElement.dataset.plugin"),
        "call-timer"
    );

    assert_eq!(
        eval(
            &view,
            "document.getElementById('updates').getClientRects().length"
        ),
        0
    );

    send(
        &view,
        &json!({ "update": {
            "automatic": true,
            "description": "<b>vibecord</b> is up to date.",
            "action": "Check now",
        } }),
    )
    .unwrap();
    eval(&view, "document.readyState");

    assert_eq!(
        eval(&view, "document.getElementById('stage').textContent"),
        "<b>vibecord</b> is up to date."
    );
    assert_eq!(
        eval(&view, "document.getElementById('automatic').checked"),
        true
    );

    eval(&view, "document.getElementById('update').click()");

    assert!(matches!(event(&messages), Event::Update));

    eval(&view, "document.getElementById('automatic').click()");

    let change = event(&messages);

    assert!(matches!(
        change,
        Event::SetAutomaticUpdates { enabled: false }
    ));
    assert_eq!(handle(&control, change).unwrap()["notice"], "Saved");

    send(
        &view,
        &Frame {
            header: None,
            ..frame
        }
        .message(),
    )
    .unwrap();
    eval(&view, "document.readyState");

    assert_eq!(
        eval(
            &view,
            "document.getElementById('close').getClientRects().length"
        ),
        1
    );

    eval(&view, "document.getElementById('close').click()");

    assert!(matches!(event(&messages), Event::Close));
}

#[test]
fn closing_settings_uses_the_same_cutout_as_the_native_close_button() {
    let pane = RECT {
        left: 514,
        top: 73,
        right: 1659,
        bottom: 959,
    };

    assert!(on_close_button(pane, 49, POINT { x: 1635, y: 97 }));

    for (x, y) in [(1609, 97), (1635, 122), (1659, 97), (500, 97), (1635, 72)] {
        assert!(!on_close_button(pane, 49, POINT { x, y }));
    }

    assert!(!on_close_button(pane, 0, POINT { x: 1635, y: 97 }));
}
