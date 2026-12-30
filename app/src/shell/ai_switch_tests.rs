use super::ui_test_support::offline_window;
use super::*;
use crate::ai_switch::Off;
use crate::chrome::side_panel::SidePanelTool;
use gpui_kit::test::TestWindowExt;

#[::core::prelude::v1::test]
fn the_shipped_app_neither_shows_nor_runs_the_assistant() {
    let _off = Off::new();
    let profile = tempfile::tempdir().unwrap();
    let (app, shell, mut ui) = offline_window(profile.path());
    ui.update(|w, cx| w.render_frame(cx));
    assert!(ui.debug_bounds("top-tabs-ai").is_none());
    assert!(!SidePanelTool::offered().any(|t| t == SidePanelTool::AiCatty));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let settings = ui.update(|w, cx| {
        shell.update(cx, |s, cx| {
            s.side_panel_state.open_domain_tool(SidePanelTool::AiCatty.into());
            assert!(!s.side_panel_state.open);
            // A saved layout that only held the assistant does not reopen.
            let saved = netcatty_domain::side_panel::create_side_panel_layout(
                SidePanelTool::AiCatty.into(), "saved".into());
            s.side_panel_state.mount_initial_layout("restored".into(), saved);
            assert!(!s.side_panel_state.tab_layouts.contains_key("restored"));
            let rt = s.settings_runtime.as_ref().unwrap();
            assert!(rt.start_external_mcp(runtime.handle()).is_err());
            s.open_settings(w, cx);
            s.settings_window(cx).unwrap()
        })
    });
    let mut settings = VisualTestContext::from_window(settings, &app);
    settings.update(|w, cx| w.render_frame(cx));
    assert!(settings.debug_bounds("settings-tab-terminal").is_some());
    assert!(settings.debug_bounds("settings-tab-ai").is_none());
    assert!(!netcatty_transport::external_mcp_loopback::shared().is_running());
}
