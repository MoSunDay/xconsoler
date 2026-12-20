use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::Duration;

use super::*;

fn tempdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xc-singleton-test-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn codec_roundtrips_all_intents_and_rejects_malformed() {
    for req in [
        IpcRequest { intent: Intent::Toggle, token: None },
        IpcRequest { intent: Intent::Toggle, token: Some("act-tok-42".into()) },
        IpcRequest { intent: Intent::Show, token: None },
        IpcRequest { intent: Intent::Dismiss, token: None },
        IpcRequest { intent: Intent::Settings, token: Some("tok-s".into()) },
    ] {
        assert_eq!(decode(&encode(&req)).unwrap(), req);
    }
    // Control chars in token are stripped cleanly on encode.
    let bad_tok = IpcRequest { intent: Intent::Show, token: Some("a\tb".into()) };
    assert_eq!(decode(&encode(&bad_tok)).unwrap().token, None);

    for bad in ["", "xc-ipc-1\ttoggle", "xc-ipc-1\tnope\t-", "bad\ttoggle\t-\n", "xc-ipc-1\ttoggle\t-\textra\n"] {
        assert!(decode(bad).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn socket_path_isolates_sessions_and_sanitizes_display() {
    let rt = PathBuf::from("/run/user/1000");
    assert_eq!(
        socket_path(Some(rt.clone()), Some("wayland-1")),
        Some(PathBuf::from("/run/user/1000/xconsoler-wayland-1.sock"))
    );
    assert_eq!(
        socket_path(Some(rt.clone()), Some("wayland-2")),
        Some(PathBuf::from("/run/user/1000/xconsoler-wayland-2.sock"))
    );
    assert_eq!(
        socket_path(Some(rt.clone()), Some("a/b c")),
        Some(PathBuf::from("/run/user/1000/xconsoler-a_b_c.sock"))
    );
    assert_eq!(socket_path(Some(rt), None), None);
    assert_eq!(socket_path(Some(PathBuf::from("/tmp")), Some("")), None);
    assert_eq!(socket_path(None, Some("wayland-1")), None);
}

#[test]
fn acquire_owns_forwards_drains_and_self_heals_stale_socket() {
    let dir = tempdir("lifecycle");
    let path = dir.join("xconsoler-wayland-1.sock");
    let req = IpcRequest { intent: Intent::Toggle, token: Some("tok-1".into()) };

    // 1. First acquire becomes owner.
    let Acquisition::Owner(owner) = acquire(&path, &req).unwrap() else {
        panic!("first acquire must own");
    };
    assert!(!owner.recovered);

    // 2. Second acquire forwards & owner drains it cleanly.
    assert!(matches!(acquire(&path, &req), Ok(Acquisition::Forwarded)));
    let drained = drain_requests(&owner);
    assert_eq!(drained, vec![req.clone()]);

    // 3. send_if_running delivers Dismiss to active owner.
    let dismiss = IpcRequest { intent: Intent::Dismiss, token: None };
    assert!(send_if_running(&path, &dismiss).unwrap());
    assert_eq!(drain_requests(&owner), vec![dismiss.clone()]);

    // 4. Clean Drop removes socket file; send_if_running returns false without creating one.
    drop(owner);
    assert!(!path.exists());
    assert!(!send_if_running(&path, &dismiss).unwrap());
    assert!(!path.exists());

    // 5. Simulate crashed owner: bind + drop raw listener (leaves dead socket file).
    let dead = UnixListener::bind(&path).unwrap();
    drop(dead);
    assert!(path.exists());
    let Acquisition::Owner(healed) = acquire(&path, &req).unwrap() else {
        panic!("stale socket must self-heal");
    };
    assert!(healed.recovered);
    drop(healed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolve_intent_distinguishes_toggle_dismiss_show_settings_and_quitting() {
    assert_eq!(resolve_intent(Intent::Toggle, false), IpcResolution::Dismiss { ime_safe: true });
    assert_eq!(resolve_intent(Intent::Dismiss, false), IpcResolution::Dismiss { ime_safe: false });
    assert_eq!(resolve_intent(Intent::Show, false), IpcResolution::ShowDedup);
    assert_eq!(resolve_intent(Intent::Settings, false), IpcResolution::OpenSettings);

    for intent in [Intent::Toggle, Intent::Dismiss, Intent::Show, Intent::Settings] {
        assert_eq!(resolve_intent(intent, true), IpcResolution::Dropped);
    }
}

#[test]
fn calloop_owner_source_wakes_on_peer_request() {
    let dir = tempdir("calloop");
    let path = dir.join("xconsoler-wayland-9.sock");
    let init_req = IpcRequest { intent: Intent::Show, token: None };
    let Acquisition::Owner(owner) = acquire(&path, &init_req).unwrap() else {
        panic!("must own");
    };
    let mut event_loop: calloop::EventLoop<(Owner, Vec<IpcRequest>)> =
        calloop::EventLoop::try_new().unwrap();
    register_owner_source(&event_loop.handle(), &owner, |(own, log)| {
        log.extend(drain_requests(own));
    })
    .unwrap();

    let sent = IpcRequest { intent: Intent::Settings, token: Some("tok-c".into()) };
    assert!(matches!(acquire(&path, &sent), Ok(Acquisition::Forwarded)));

    let mut data = (owner, Vec::new());
    event_loop.dispatch(Some(Duration::from_millis(50)), &mut data).unwrap();
    assert_eq!(data.1, vec![sent]);
    drop(data);
    let _ = std::fs::remove_dir_all(&dir);
}
