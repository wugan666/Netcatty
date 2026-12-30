//! The Settings switches and the clear button act on a running terminal's traces.
use super::ui_test_support::{click, scroll_click, window};
use super::*;
use netcatty_domain::models::ShellHistoryEntry;
use gpui_kit::test::TestWindowExt;

#[cfg(unix)]
#[::core::prelude::v1::test]
fn replay_switch_and_clear_button_reach_open_terminals() {
    let profile = tempfile::tempdir().unwrap();
    let (app, shell, mut ui) = window(profile.path());
    let until = |ui: &mut VisualTestContext, what: &str, ready: &mut dyn FnMut(&mut App) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            ui.cx.background_executor.advance_clock(std::time::Duration::from_millis(10));
            ui.run_until_parked();
            ui.update(|w, cx| w.render_frame(cx));
            if ui.update(|_, cx| ready(cx)) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let run = |ui: &mut VisualTestContext, word: &'static str| -> String {
        let (id, terminal) = ui.update(|_, cx| shell.update(cx, |s, cx| {
            s.start_local_tab(Some(netcatty_transport::LocalShellInfo {
                id: "sh".into(), name: "Local shell".into(), path: "/bin/sh".into(),
                args: vec!["-i".into()], is_default: false,
            }), cx);
            let id = s.workspace_controller.focused_session_id(&s.active_tab_id, cx).unwrap();
            let terminal = s.workspace_controller.sessions.get_session(&id).unwrap();
            (id, terminal)
        }));
        until(ui, "local shell", &mut |cx| terminal.read(cx).status == netcatty_terminal::SessionStatus::Connected);
        ui.read(|cx| terminal.read(cx).sink.send_bytes(format!("echo {word}; exit 3\r").into()));
        until(ui, "ended session recorded", &mut |cx| {
            shell.read(cx).vault_runtime.as_ref().unwrap().snapshot().connection_logs.iter()
                .any(|l| l.session_id.as_deref() == Some(&id) && l.end_time.is_some())
        });
        id
    };
    let replay = |id: &str| {
        let vault = VaultRuntime::open_in_dir(profile.path().into(), true).unwrap();
        let log = vault.snapshot().connection_logs.iter().find(|l| l.session_id.as_deref() == Some(id)).cloned();
        log.map(|log| vault.load_connection_log_terminal_data(&log.id).map(|t| t.to_string()))
    };
    let unasked = run(&mut ui, "UNASKED");
    assert_eq!(replay(&unasked), Some(None), "output is not saved until the user asks for it");

    let handle = ui.update(|w, cx| shell.update(cx, |s, cx| {
        s.open_settings(w, cx);
        s.settings_window(cx).unwrap()
    }));
    let mut settings = VisualTestContext::from_window(handle, &app);
    settings.update(|w, cx| w.render_frame(cx));
    scroll_click(&mut settings, "settings-tab-system");
    scroll_click(&mut settings, "sys-save-replay");
    let first = run(&mut ui, "KEPT");
    assert!(replay(&first).unwrap().unwrap().contains("KEPT"));
    scroll_click(&mut settings, "sys-save-replay");
    scroll_click(&mut settings, "sys-record-commands");
    let saved = SettingsRuntime::open_in_dir(profile.path().into()).unwrap();
    assert!(!saved.settings().terminal_settings.saves_replay());
    assert!(!saved.settings().terminal_settings.records_commands());
    let second = run(&mut ui, "PRIVATE");
    assert_eq!(replay(&second), Some(None), "the connection is listed, its output is not saved");

    ui.update(|_, cx| shell.update(cx, |s, cx| {
        let vault = s.vault_runtime.as_mut().unwrap();
        vault.update_shell_history(false, |rows, _| rows.push(ShellHistoryEntry {
            id: "typed".into(), command: "mysql -psecret".into(), session_id: "s".into(),
            host_label: "H".into(), host_id: "h".into(), timestamp: 1, extras: Default::default(),
        })).unwrap();
        cx.notify();
    }));
    scroll_click(&mut settings, "sys-clear-traces");
    settings.update(|w, cx| w.render_frame(cx));
    click(&mut settings, "sys-clear-traces-confirm-cancel");
    assert!(replay(&first).is_some(), "cancel keeps everything");
    scroll_click(&mut settings, "sys-clear-traces");
    settings.update(|w, cx| w.render_frame(cx));
    click(&mut settings, "sys-clear-traces-confirm-confirm");
    ui.run_until_parked();
    ui.update(|_, cx| {
        let shell = shell.read(cx);
        let live = shell.vault_runtime.as_ref().unwrap().snapshot();
        assert!(live.connection_logs.is_empty() && live.shell_history.is_empty());
        assert!(shell.side_panel_state.history.global_entries.is_empty());
    });
    // A later save of the main window must not bring the old rows back.
    ui.update(|_, cx| shell.update(cx, |s, _| {
        s.vault_runtime.as_mut().unwrap().create_group("Later").unwrap();
    }));
    let disk = VaultRuntime::open_in_dir(profile.path().into(), true).unwrap();
    assert!(disk.snapshot().connection_logs.is_empty() && disk.snapshot().shell_history.is_empty());
    assert!(disk.payload().custom_groups.iter().any(|g| g == "Later"));
    app.quit();
}
