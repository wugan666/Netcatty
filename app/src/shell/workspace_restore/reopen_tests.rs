use super::*;
use crate::shell::ui_test_support::{click, connection_action, wait, window};
use gpui_kit::test::TestWindowExt;
use netcatty_terminal::{SessionStatus, TerminalSessionEntity};
use serde_json::json;
use std::time::Duration;

fn session(shell: &Entity<NetcattyShell>, tab: &str, cx: &App) -> Option<Entity<TerminalSessionEntity>> {
    let controller = &shell.read(cx).workspace_controller;
    controller.sessions.get_session(&controller.focused_session_id(tab, cx)?)
}

fn screen(terminal: &Entity<TerminalSessionEntity>, ui: &mut VisualTestContext) -> String {
    ui.read(|cx| terminal.read(cx).screen_snapshot_text(200))
}

fn send(terminal: &Entity<TerminalSessionEntity>, ui: &mut VisualTestContext, text: &str) {
    ui.read(|cx| terminal.read(cx).sink.send_bytes(bytes::Bytes::copy_from_slice(text.as_bytes())));
}

fn size(terminal: &Entity<TerminalSessionEntity>, ui: &mut VisualTestContext) -> (usize, usize) {
    ui.read(|cx| terminal.read(cx).engine.dimensions())
}

fn write_waiting_tabs(root: &std::path::Path, ids: &[&str]) {
    let mut layouts = BTreeMap::new();
    let mut tabs = Vec::new();
    for id in ids {
        let tab = serde_json::from_value(json!({"tabId":id,"title":id,"protocol":"local","localShell":"/bin/sh"})).unwrap();
        let mut layout = RestoredWorkspace::from_single_tab(&tab);
        layout.awaiting_reconnect.push(layout.focused_session_id.clone());
        layouts.insert(id, layout);
        tabs.push(tab);
    }
    std::fs::write(root.join("session-restore.json"), json!({
        "tabs":tabs,"workspaces":layouts,"activeTabId":ids[0],"savedAtMs":0
    }).to_string()).unwrap();
}

#[::core::prelude::v1::test]
fn restored_shells_reopen_by_themselves_at_the_visible_size() {
    for enabled in [true, false] {
        let root = tempfile::tempdir().unwrap();
        SettingsRuntime::open_in_dir(root.path().into()).unwrap().update_settings(|settings| {
            settings.extras.insert("systemPrefs".into(), json!({"restorePreviousSession":true}));
            settings.terminal_settings.ssh_auto_reconnect_enabled = enabled;
        }).unwrap();
        write_waiting_tabs(root.path(), &["front", "hidden", "last"]);
        let (app, shell, mut ui) = window(root.path());
        ui.update(|_, cx| shell.update(cx, |s, cx| s.mount_restored_terminals(cx)));
        let all: Vec<_> = ["front", "hidden", "last"].map(|id| ui.read(|cx| session(&shell, id, cx).unwrap())).into();
        wait(&mut ui, "every restored shell is running", |ui| {
            ui.cx.background_executor.advance_clock(Duration::from_millis(50));
            ui.read(|cx| all.iter().all(|t| t.read(cx).status == SessionStatus::Connected))
        });
        let visible = size(&all[0], &mut ui);
        assert_ne!(visible, (80, 24), "the test window must not hide the default size");
        for terminal in &all {
            assert_eq!(size(terminal, &mut ui), visible);
            send(terminal, &mut ui, "stty size\r");
            let expected = format!("{} {}", visible.1, visible.0);
            wait(&mut ui, "the shell sees the visible size", |ui| screen(terminal, ui).contains(&expected));
        }
        app.quit();
    }
}

#[::core::prelude::v1::test]
fn a_reconnected_shell_starts_at_the_size_on_screen() {
    let root = tempfile::tempdir().unwrap();
    let (app, shell, mut ui) = window(root.path());
    let terminal = ui.update(|w, cx| shell.update(cx, |s, cx| {
        // The dialog covers the terminal, so its grid does not change meanwhile.
        netcatty_terminal::view::DisconnectedNoticeMode::publish("dialog", cx);
        s.start_local_tab(Some(netcatty_transport::LocalShellInfo {
            id: "sh".into(), name: "sh".into(), path: "/bin/sh".into(), args: vec!["-i".into()], is_default: false,
        }), cx);
        w.refresh();
        let id = s.workspace_controller.focused_session_id(&s.active_tab_id, cx).unwrap();
        s.workspace_controller.sessions.get_session(&id).unwrap()
    }));
    let connected = |ui: &mut VisualTestContext| ui.read(|cx| terminal.read(cx).status == SessionStatus::Connected);
    wait(&mut ui, "shell", connected);
    send(&terminal, &mut ui, "exit 3\r");
    wait(&mut ui, "shell ended", |ui| ui.read(|cx| terminal.read(cx).status == SessionStatus::Disconnected));
    let before = size(&terminal, &mut ui);
    assert_ne!(before, (80, 24));
    ui.update(|_, cx| shell.update(cx, |s, cx| {
        let id = terminal.read(cx).session_id.clone();
        assert!(s.reconnect_terminal_session(&id, cx));
    }));
    wait(&mut ui, "new shell", connected);
    send(&terminal, &mut ui, "stty size\r");
    let expected = format!("{} {}", before.1, before.0);
    wait(&mut ui, "size", |ui| screen(&terminal, ui).contains(&expected));
    app.quit();
}

/// A shell that believes in another width moves up too far when it replaces a
/// wrapped history line, and so erases the output above the prompt.
#[::core::prelude::v1::test]
fn browsing_long_history_keeps_the_screen_intact_after_a_reconnect() {
    let root = tempfile::tempdir().unwrap();
    let history = root.path().join("history");
    let commands: Vec<String> = [3, 25, 1, 18, 2, 30, 4].iter().enumerate()
        .map(|(i, words)| format!("echo entry{i} {}end{i}", "abcdefghi ".repeat(*words))).collect();
    std::fs::write(&history, commands.join("\n") + "\n").unwrap();
    let rc = root.path().join("rc");
    std::fs::write(&rc, format!(
        "HISTFILE='{}'\nHISTCONTROL=\nPS1='root@host:~# '\nfor i in 1 2 3 4 5 6 7 8; do echo \"above-$i\"; done\n",
        history.display())).unwrap();
    let (app, shell, mut ui) = window(root.path());
    let terminal = ui.update(|w, cx| shell.update(cx, |s, cx| {
        netcatty_terminal::view::DisconnectedNoticeMode::publish("dialog", cx);
        s.start_local_tab(Some(netcatty_transport::LocalShellInfo {
            id: "bash".into(), name: "bash".into(), path: "/bin/bash".into(),
            args: vec!["--noprofile".into(), "--rcfile".into(), rc.display().to_string(), "-i".into()],
            is_default: false,
        }), cx);
        w.refresh();
        let id = s.workspace_controller.focused_session_id(&s.active_tab_id, cx).unwrap();
        s.workspace_controller.sessions.get_session(&id).unwrap()
    }));
    for reconnected in [false, true] {
        if reconnected {
            send(&terminal, &mut ui, "\u{3}");
            wait(&mut ui, "empty prompt", |ui| screen(&terminal, ui).trim_end().ends_with("root@host:~#"));
            // The next shell has to read the same history.
            send(&terminal, &mut ui, "unset HISTFILE; clear; exit 3\r");
            wait(&mut ui, "shell ended", |ui| ui.read(|cx| terminal.read(cx).status == SessionStatus::Disconnected));
            ui.update(|_, cx| shell.update(cx, |s, cx| {
                let id = terminal.read(cx).session_id.clone();
                assert!(s.reconnect_terminal_session(&id, cx));
            }));
        }
        wait(&mut ui, "prompt", |ui| ui.read(|cx| terminal.read(cx).status == SessionStatus::Connected)
            && screen(&terminal, ui).trim_end().ends_with("root@host:~#")
            && screen(&terminal, ui).contains("above-8"));
        assert_ne!(size(&terminal, &mut ui).0, 80);
        let flat = |ui: &mut VisualTestContext| screen(&terminal, ui).replace(['\n', '\r'], "");
        for (i, command) in commands.iter().enumerate().rev() {
            send(&terminal, &mut ui, "\u{1b}[A");
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !flat(&mut ui).trim_end().ends_with(&format!("end{i}")) && std::time::Instant::now() < deadline {
                ui.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            let text = flat(&mut ui);
            assert!(text.contains(&format!("root@host:~# {command}")), "entry {i}, reconnected {reconnected}: {text}");
            for line in 1..=8 {
                assert!(text.contains(&format!("above-{line}")), "entry {i} erased above-{line}: {text}");
            }
        }
    }
    app.quit();
}

/// Needs the test-lab SSH host on 127.0.0.1:22222 with its `demo-session`.
#[::core::prelude::v1::test]
#[ignore = "requires isolated SSH server"]
fn a_tmux_tab_returns_to_its_session_after_network_loss_and_restart() {
    let root = tempfile::tempdir().unwrap();
    SettingsRuntime::open_in_dir(root.path().into()).unwrap().update_settings(|settings| {
        settings.extras.insert("systemPrefs".into(), json!({"restorePreviousSession":true}));
    }).unwrap();
    let (app, shell, mut ui) = window(root.path());
    let rt = ui.update(|_, cx| TokioRuntime::handle(cx));
    let listener = rt.block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0))).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (cuts, _) = tokio::sync::broadcast::channel::<()>(16);
    let signals = cuts.clone();
    // A separate runtime: the relay has to outlive the first window.
    let relay = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let listener = { let _guard = relay.enter(); tokio::net::TcpListener::from_std(listener.into_std().unwrap()).unwrap() };
    relay.spawn(async move {
        while let Ok((mut local, _)) = listener.accept().await {
            let mut cut = signals.subscribe();
            tokio::spawn(async move {
                let mut target = tokio::net::TcpStream::connect(("127.0.0.1", 22222)).await.unwrap();
                tokio::select! { _ = cut.recv() => {}, _ = tokio::io::copy_bidirectional(&mut local, &mut target) => {} }
            });
        }
    });
    ui.update(|w, cx| shell.update(cx, |s, cx| {
        let host = netcatty_domain::models::Host {
            id: "lab".into(), hostname: "127.0.0.1".into(), label: "Lab".into(), port: Some(port),
            username: "testuser".into(), password: Some(std::env::var("NETCATTY_SSH_TEST_PASSWORD").unwrap()),
            ..Default::default()
        };
        s.vault_runtime.as_mut().unwrap().upsert_host(host.clone()).unwrap();
        s.ungrouped_hosts = vec![crate::runtime::vault_runtime::domain_host_to_ui(&host)];
        s.handle_vault_action(VaultAction::ActivateHost(host.id), w, cx);
    }));
    let trust = connection_action(&mut ui, "terminal.hostKey.addAndContinue");
    wait(&mut ui, "host key", |ui| ui.debug_bounds(trust).is_some());
    click(&mut ui, trust);
    let source = ui.read(|cx| session(&shell, &shell.read(cx).active_tab_id, cx).unwrap());
    wait(&mut ui, "source", |ui| ui.read(|cx| source.read(cx).status == SessionStatus::Connected));
    let tab = ui.update(|w, cx| shell.update(cx, |s, cx| {
        let id = source.read(cx).session_id.clone();
        let run = SessionCommand::tmux(SessionTmuxTarget { session: "demo-session".into(), window: None });
        assert!(s.open_session_command_tab(&id, run, w, cx));
        s.active_tab_id.clone()
    }));
    let terminal = ui.read(|cx| session(&shell, &tab, cx).unwrap());
    // Printed inside tmux only: a plain login shell has no pane and fails.
    let inside = |ui: &mut VisualTestContext, terminal: &Entity<TerminalSessionEntity>, mark: &str| {
        wait(ui, "tmux on screen", |ui| {
            ui.cx.background_executor.advance_clock(Duration::from_millis(50));
            screen(terminal, ui).contains("[demo-ses")
        });
        let (cols, rows) = size(terminal, ui);
        assert_ne!((cols, rows), (80, 24));
        send(terminal, ui, &format!("clear; echo {mark}-$(tmux display -p '#{{client_width}}x#{{client_height}}')\r"));
        let expected = format!("{mark}-{cols}x{rows}");
        wait(ui, "tmux client has the size on screen", |ui| screen(terminal, ui).contains(&expected));
    };
    inside(&mut ui, &terminal, "first");
    cuts.send(()).unwrap();
    wait(&mut ui, "loss noticed", |ui| ui.read(|cx| terminal.read(cx).auto_reconnect_notice.is_some()));
    ui.cx.background_executor.advance_clock(Duration::from_secs(5));
    wait(&mut ui, "reconnected", |ui| ui.read(|cx| terminal.read(cx).status == SessionStatus::Connected));
    inside(&mut ui, &terminal, "again");
    ui.update(|_, cx| shell.read(cx).persist_session_tabs(cx));
    drop((terminal, source, shell));
    app.quit();

    let (app, shell, mut ui) = window(root.path());
    ui.update(|_, cx| shell.update(cx, |s, cx| s.mount_restored_terminals(cx)));
    let terminal = ui.read(|cx| session(&shell, &tab, cx).unwrap());
    wait(&mut ui, "restored tab connects without a click", |ui| {
        ui.cx.background_executor.advance_clock(Duration::from_millis(50));
        ui.read(|cx| terminal.read(cx).status == SessionStatus::Connected)
    });
    inside(&mut ui, &terminal, "restart");
    assert!(!screen(&terminal, &mut ui).contains("set-option"), "the attach command must not be typed");
    send(&terminal, &mut ui, "\u{2}d");
    wait(&mut ui, "detached", |ui| screen(&terminal, ui).contains("[detached"));
    send(&terminal, &mut ui, "history | grep -c 'mouse[ ]on'; echo left-$((40+2))\r");
    wait(&mut ui, "a login shell stays after detaching", |ui| screen(&terminal, ui).contains("left-42"));
    assert!(screen(&terminal, &mut ui).lines().any(|line| line.trim() == "0"), "history must stay clean");
    app.quit();
    relay.shutdown_background();
}

/// The installed profile belongs to the whole process, so every launch is its own.
#[::core::prelude::v1::test]
#[ignore = "uses the system credential store: run in an isolated session"]
fn ssh_tabs_of_the_shared_profile_connect_after_a_restart() {
    use netcatty_domain::{FileVaultStore, profile_directory::{profile_directory, set_profile_detached}};
    const STEP: &str = "NETCATTY_TEST_SHARED_REOPEN";
    if let Ok(step) = std::env::var(STEP) {
        FileVaultStore::connect_installed_desktop().unwrap();
        let root = profile_directory().unwrap();
        if step.starts_with("seed") {
            let host: netcatty_domain::models::Host = serde_json::from_value(json!({
                "id":"h", "label":"Lab", "hostname":"127.0.0.1", "port":9, "username":"user", "password":"fixture",
                "protocol":"ssh", "tags":[], "os":"linux", "createdAt":1
            })).unwrap();
            VaultRuntime::open_default().unwrap().upsert_host(host).unwrap();
            SettingsRuntime::open_default().unwrap().update_settings(|s| {
                s.terminal_settings.ssh_auto_reconnect_enabled = step == "seed-on";
            }).unwrap();
            let (app, shell, mut ui) = window(&root);
            ui.update(|w, cx| shell.update(cx, |s, cx| {
                assert!(s.vault_runtime.as_ref().unwrap().shares_desktop());
                s.handle_vault_action(VaultAction::ActivateHost("h".into()), w, cx);
                // Nothing listens there, so mark the second tab instead of entering tmux.
                s.handle_vault_action(VaultAction::ActivateHost("h".into()), w, cx);
            }));
            let second = ui.read(|cx| session(&shell, &shell.read(cx).active_tab_id, cx).unwrap());
            ui.update(|_, cx| second.update(cx, |t, _| {
                t.tmux_target = Some(SessionTmuxTarget { session: "netcatty".into(), window: None });
            }));
            ui.run_until_parked();
            ui.update(|_, cx| shell.read(cx).persist_session_tabs(cx));
            app.quit();
            return;
        }
        // As on a slow start: the window is open before the profile is attached.
        set_profile_detached(true);
        let app = crate::shell::ui_test_support::test_app();
        let (handle, shell) = app.update(|cx| {
            gpui_kit::init(cx);
            netcatty_ui::init_markdown_editor(cx);
            UiInputRegistry::init(cx);
            ResizeLayoutGlobal::init(cx);
            TokioRuntime::init(cx);
            let appearance = crate::theme::init_appearance(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| NetcattyShell::with_storage(appearance, None, None, window, cx))
            }).unwrap()
        });
        let mut ui = VisualTestContext::from_window(handle, &app);
        set_profile_detached(false);
        ui.update(|w, cx| shell.update(cx, |s, cx| s.attach_profile(w, cx)));
        ui.run_until_parked();
        let tabs = ui.read(|cx| shell.read(cx).tabs.iter().map(|t| (t.id.clone(), t.title.clone())).collect::<Vec<_>>());
        assert_eq!(tabs.len(), 2, "{tabs:?}");
        let started = |ui: &mut VisualTestContext| ui.read(|cx| tabs.iter().map(|(id, _)| {
            session(&shell, id, cx).is_some_and(|s| !s.read(cx).restore_disconnected)
        }).collect::<Vec<_>>());
        for _ in 0..40 {
            ui.cx.background_executor.advance_clock(Duration::from_millis(50));
            ui.run_until_parked();
            ui.update(|w, cx| w.render_frame(cx));
        }
        eprintln!("REOPEN {step} {tabs:?} started {:?}", started(&mut ui));
        assert_eq!(started(&mut ui), [true; 2]);
        app.quit();
        return;
    }
    for steps in [["seed-on", "open-on"], ["seed-off", "open-off"]] {
        let home = tempfile::tempdir().unwrap();
        for step in steps {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", std::thread::current().name().unwrap(), "--ignored", "--nocapture"]).env(STEP, step);
            for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "APPDATA", "LOCALAPPDATA"] {
                let dir = home.path().join(name);
                std::fs::create_dir_all(&dir).unwrap();
                child.env(name, dir);
            }
            assert!(child.status().unwrap().success(), "{step}");
        }
    }
}
