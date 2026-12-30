//! What this computer keeps about terminal use, and one button to erase it.
use super::sections::{render_toggle, section_block, setting_row, spaced_setting_card};
use super::sidebar_search::SearchTarget as _;
use super::*;
use crate::runtime::vault_runtime::UsageTracesCleared;
use netcatty_domain::models::TerminalSettings;

#[derive(Default)]
pub(super) struct UsageTraces {
    confirm: bool,
}

fn change(view: &mut SettingsWindowView, edit: fn(&mut TerminalSettings), cx: &mut Context<SettingsWindowView>) {
    if let Some(settings) = view.settings_runtime.as_mut() {
        if let Err(e) = settings.update_settings(|s| edit(&mut s.terminal_settings)) {
            crate::chrome::overlays::toast_error(e.to_string(), None);
        }
    }
    cx.notify();
}

fn clear(view: &mut SettingsWindowView, cx: &mut Context<SettingsWindowView>) {
    let Some(vault) = view.vault_runtime.as_ref() else { return };
    // Work on the latest saved profile, not on what this window loaded earlier.
    let result = vault.reopen().and_then(|mut latest| latest.clear_usage_traces().map(|()| latest));
    let root = vault.root_dir().to_path_buf();
    let m = netcatty_ui::i18n::Messages::current(cx);
    match result {
        Ok(latest) => {
            view.vault_runtime = Some(latest);
            crate::chrome::overlays::toast_success(m.text("settings.usageTraces.cleared").to_owned(), None);
        }
        Err(e) => {
            crate::chrome::overlays::toast_error(e.to_string(), None);
        }
    }
    cx.set_global(UsageTracesCleared(root));
    view.state.ssh_debug_log_size = None;
    view.refresh_temp_dir_metrics();
    cx.notify();
}

pub(super) fn render(view: &SettingsWindowView, cx: &mut Context<SettingsWindowView>) -> AnyElement {
    let tokens = view.tokens(cx);
    let ui = crate::ui_bridge::to_ui_tokens(&tokens);
    let t = netcatty_ui::i18n::Messages::current(cx);
    let prefs = view.settings_runtime.as_ref().map(|r| &r.settings().terminal_settings);
    let replay = prefs.is_some_and(TerminalSettings::saves_replay);
    let commands = prefs.is_none_or(TerminalSettings::records_commands);
    let rows = vec![
        setting_row(
            &tokens,
            t.text("settings.usageTraces.replay"),
            Some(t.text("settings.usageTraces.replayDesc")),
            render_toggle("sys-save-replay", &tokens, replay, |v, _, cx| {
                change(v, |s| s.save_terminal_replay = Some(!s.saves_replay()), cx)
            }, cx),
        )
        .at_setting("system-save-terminal-replay", view, cx),
        setting_row(
            &tokens,
            t.text("settings.usageTraces.commands"),
            Some(t.text("settings.usageTraces.commandsDesc")),
            render_toggle("sys-record-commands", &tokens, commands, |v, _, cx| {
                change(v, |s| s.record_command_history = Some(!s.records_commands()), cx)
            }, cx),
        )
        .at_setting("system-record-command-history", view, cx),
        setting_row(
            &tokens,
            t.text("settings.usageTraces.clear"),
            Some(t.text("settings.usageTraces.clearDesc")),
            div().debug_selector(|| "sys-clear-traces".into()).child(
                NcButton::new("sys-clear-traces", &ui)
                    .variant(NcButtonVariant::Outline)
                    .size(NcButtonSize::Sm)
                    .icon(IconName::Trash)
                    .icon_size(px(14.))
                    .text_colors(tokens.destructive, tokens.destructive)
                    .gap_px(px(6.))
                    .label(t.text("settings.usageTraces.clearButton"))
                    .disabled(view.vault_runtime.is_none())
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.usage_traces.confirm = true;
                        cx.notify();
                    })),
            ),
        )
        .at_setting("system-clear-usage-traces", view, cx),
    ];
    let section = section_block(&tokens, t.text("settings.usageTraces.title"), spaced_setting_card(&tokens, rows));
    if !view.usage_traces.confirm {
        return section.into_any_element();
    }
    let close = |entity: WeakEntity<SettingsWindowView>, erase: bool| {
        move |cx: &mut App| {
            let _ = entity.update(cx, |v, cx| {
                v.usage_traces.confirm = false;
                if erase {
                    clear(v, cx);
                }
                cx.notify();
            });
        }
    };
    let weak = cx.entity().downgrade();
    let (cancel, dismiss, accept) = (close(weak.clone(), false), close(weak.clone(), false), close(weak, true));
    div()
        .child(section)
        .child(
            NcConfirmDialog::new(
                "sys-clear-traces-confirm",
                t.text("settings.usageTraces.confirmTitle"),
                t.text("settings.usageTraces.confirmDesc"),
                &ui,
            )
            .destructive(true)
            .confirm_label(t.text("settings.usageTraces.clearButton"))
            .cancel_label(t.text("common.cancel"))
            .on_cancel(move |_, _, cx| cancel(cx))
            .on_dismiss(move |_, cx| dismiss(cx))
            .on_confirm(move |_, _, cx| accept(cx)),
        )
        .into_any_element()
}
