use super::paste_tests::with_window;
use super::*;
use crate::input::KeyboardPreferences;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{ClipboardEntry, ClipboardItem, ExternalPaths, Image, ImageFormat, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

fn windows_keys(ui: &mut VisualTestContext, view: &Entity<TerminalView>, on: bool) {
    ui.update(|w, cx| {
        cx.set_global(KeyboardPreferences { windows_keys: on, ..Default::default() });
        view.read(cx).focus_handle.clone().focus(w, cx);
        w.render_frame(cx);
    });
}

fn print_and_select(ui: &mut VisualTestContext, session: &Entity<TerminalSessionEntity>, text: &str) {
    ui.update(|w, cx| {
        session.update(cx, |s, cx| {
            s.engine.feed_bytes(text.as_bytes());
            cx.notify();
            s.engine.select_all();
        });
        w.render_frame(cx);
    });
}

fn right_click(ui: &mut VisualTestContext) {
    let at = ui.debug_bounds("terminal-file-drop-target").unwrap().center();
    ui.simulate_mouse_down(at, MouseButton::Right, Default::default());
    ui.simulate_mouse_up(at, MouseButton::Right, Default::default());
    ui.run_until_parked();
}

fn clipboard(ui: &mut VisualTestContext) -> Option<String> {
    ui.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

#[::core::prelude::v1::test]
fn copy_dismisses_the_selection_and_the_next_press_interrupts() {
    with_window(|ui, view, session, sink| {
        windows_keys(ui, &view, true);
        print_and_select(ui, &session, "picked");
        ui.simulate_keystrokes("ctrl-c");
        assert!(clipboard(ui).unwrap().contains("picked"));
        assert_eq!(sink.written_utf8(), "");
        assert!(!ui.update(|_, cx| session.read(cx).engine.has_selection()));
        ui.simulate_keystrokes("ctrl-c");
        assert_eq!(sink.written_utf8(), "\x03");
        ui.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("pasted".into())));
        ui.simulate_keystrokes("ctrl-v");
        assert_eq!(sink.written_utf8(), "\x03pasted");
        ui.simulate_keystrokes("ctrl-shift-f");
        assert!(ui.update(|_, cx| session.read(cx).search.open));
        assert_eq!(sink.written_utf8(), "\x03pasted");
    });
}

#[::core::prelude::v1::test]
fn disabled_windows_keys_leave_control_chords_to_the_program() {
    with_window(|ui, view, session, sink| {
        windows_keys(ui, &view, false);
        print_and_select(ui, &session, "picked");
        ui.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("kept".into())));
        ui.simulate_keystrokes("ctrl-v");
        assert_eq!(sink.written_utf8(), "\x16");
        assert_eq!(clipboard(ui).as_deref(), Some("kept"));
    });
}

#[::core::prelude::v1::test]
fn right_click_copies_a_selection_and_pastes_without_one() {
    with_window(|ui, view, session, sink| {
        windows_keys(ui, &view, true);
        ui.update(|_, cx| {
            cx.set_global(crate::input::MousePreferences { right: "paste", ..Default::default() });
            cx.write_to_clipboard(ClipboardItem::new_string("older".into()));
        });
        print_and_select(ui, &session, "picked");
        right_click(ui);
        assert!(clipboard(ui).unwrap().contains("picked"));
        assert_eq!(sink.written_utf8(), "");
        ui.update(|w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("newer".into()));
            w.render_frame(cx);
        });
        right_click(ui);
        assert_eq!(sink.written_utf8(), "newer");
    });
}

#[::core::prelude::v1::test]
fn text_wins_over_an_attached_image_and_one_copied_image_file_uploads() {
    with_window(|ui, view, session, sink| {
        let sent: Rc<RefCell<Vec<Option<ClipboardImage>>>> = Default::default();
        let dir = std::env::temp_dir().join(format!("netcatty-copied-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let (photo, notes, empty) = (file("photo.PNG", b"x"), file("notes.txt", b"x"), file("empty.png", b""));
        ui.update(|_, cx| {
            cx.set_global(crate::input::PastePreferences::from(&netcatty_domain::models::TerminalSettings::default()));
            session.update(cx, |s, _| {
                s.protocol = "ssh".into();
                s.file_drop_policy = netcatty_domain::protocol::terminal_drop_policy(Some("ssh"), false, false);
            });
            let sent = sent.clone();
            view.update(cx, |v, _| {
                v.callbacks.on_clipboard_image = Some(Rc::new(move |_, image, _| sent.borrow_mut().push(image)));
            });
            assert!(view.read(cx).can_upload_clipboard_image(cx));
        });
        let bitmap = || ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, vec![1]));
        let text = |value: &str| ClipboardItem::new_string(value.into()).entries.remove(0);
        let files = |paths: &[&std::path::PathBuf]| -> ClipboardEntry {
            ClipboardEntry::ExternalPaths(ExternalPaths(paths.iter().map(|p| (*p).clone()).collect()))
        };
        let paste = |ui: &mut VisualTestContext, entries: Vec<ClipboardEntry>, force: bool| {
            ui.update(|w, cx| {
                let mut item = ClipboardItem::new_string(String::new());
                item.entries = entries;
                cx.write_to_clipboard(item);
                view.update(cx, |v, cx| v.paste_clipboard(force, w, cx));
            });
            sent.borrow_mut().drain(..).collect::<Vec<_>>()
        };
        assert!(paste(ui, vec![text("words"), bitmap()], false).is_empty());
        assert_eq!(sink.written_utf8(), "words");
        assert!(matches!(paste(ui, vec![text("words"), bitmap()], true)[..], [Some(ClipboardImage::Bitmap(_))]));
        assert!(matches!(paste(ui, vec![text(" \n"), bitmap()], false)[..], [Some(ClipboardImage::Bitmap(_))]));
        match &paste(ui, vec![bitmap(), files(&[&photo])], false)[..] {
            [Some(ClipboardImage::File(path))] => assert_eq!(path, &photo),
            other => panic!("expected the copied file, got {other:?}"),
        }
        for ignored in [&[&photo, &photo][..], &[&notes][..], &[&empty][..]] {
            assert!(paste(ui, vec![files(ignored)], false).is_empty(), "{ignored:?}");
        }
        assert_eq!(sink.written_utf8(), "words");
        std::fs::remove_dir_all(&dir).unwrap();
    });
}
