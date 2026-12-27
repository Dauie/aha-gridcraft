//! Native batches through the real cell editor and its raw input hook.
use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
use gridcraft_engine::{Session, core::CellRef};
use serde_json::json;

use crate::SheetApp;

struct Window {
    app: SheetApp,
    ctx: egui::Context,
}

impl Window {
    fn open() -> Self {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        ctx.set_fonts(crate::theme::pinned_font_definitions());
        crate::theme::apply(&ctx, false);
        let mut session = Session::new();
        session.new_workbook();
        let mut app = SheetApp::new(session, Default::default());
        app.use_prepared_fonts();
        let mut window = Self { app, ctx };
        window.frame(vec![]);
        window
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<Key> {
        let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))), events, ..Default::default() };
        self.app.raw_input_hook(&self.ctx, &mut raw);
        let delivered = raw.events.iter().filter_map(|event| match event {
            Event::Key { key, pressed: true, .. } => Some(*key),
            _ => None,
        }).collect();
        self.app.before_input(&self.ctx);
        let mut out = self.ctx.run_ui(raw, |ui| {
            self.app.logic(ui.ctx());
            self.app.ui(ui);
        });
        out.textures_delta.clear();
        delivered
    }
}

fn key(key: Key) -> Vec<Event> {
    [true, false].map(|pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }).to_vec()
}

fn assert_typed_cell_committed(window: &Window, to: &str) {
    assert!(window.app.editor.is_none(), "the cell editor closed after commit");
    let doc = window.app.session.doc().unwrap();
    assert_eq!(doc.selection.active.a1(), to);
    assert_eq!(doc.wb.active().unwrap().value(CellRef::new(0, 0)), gridcraft_engine::core::Value::text("typed"));
}

fn commit_a_focused_cell_in_one_frame(action: Key, to: &str, editor_frames: usize) {
    let mut window = Window::open();
    window.app.begin_edit(Some("typed".into()), false);
    for _ in 0..editor_frames {
        window.frame(vec![]); // Let the real editor take focus, without injecting a focus ID.
    }
    assert_eq!(window.ctx.memory(|m| m.focused()), Some(egui::Id::unique("gridcraft.cell_editor")));
    assert_eq!(window.frame(key(action)), [action], "the hook delivers {action:?} in this frame");
    assert_typed_cell_committed(&window, to);
}

#[test]
fn tab_right_after_typing_into_an_unedited_cell_commits_and_moves_right() {
    let mut window = Window::open();
    window.frame(vec![Event::Text("typed".into())]);
    assert_eq!(window.app.editor.as_ref().map(|editor| editor.text.as_str()), Some("typed"));
    window.frame(key(Key::Tab));
    // The hook may hold Tab while the newly opened field settles. The text must still commit and move right.
    for _ in 0..4 {
        window.frame(vec![]);
    }
    assert_typed_cell_committed(&window, "B1");
}

#[test]
fn tab_commits_an_established_cell_editor_in_its_input_frame() {
    // egui's Tab filter takes effect after a pass in which the editor already had focus.
    commit_a_focused_cell_in_one_frame(Key::Tab, "B1", 2);
}

#[test]
fn return_commits_the_newly_focused_cell_without_an_idle_frame() {
    commit_a_focused_cell_in_one_frame(Key::Enter, "A2", 1);
}

#[test]
fn end_in_the_same_native_batch_as_a_click_moves_the_cell_editor_caret() {
    let mut window = Window::open();
    window.app.run("cell.set", json!({"cell": "A1", "input": "abcdef"})).unwrap();
    window.app.begin_edit(None, false);
    window.frame(vec![]);
    window.frame(vec![]);
    let sh = window.app.session.doc().unwrap().wb.active().unwrap();
    let geo = crate::grid::Geo::new(sh, window.app.grid.rect.unwrap(), window.app.view().scroll);
    let cell = geo.screen_cell_rect(sh, CellRef::new(0, 0));
    let at = egui::pos2(cell.left() + 6.0, cell.center().y);
    let mut batch = vec![Event::PointerMoved(at)];
    for pressed in [true, false] {
        batch.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    batch.extend(key(Key::End));
    assert_eq!(window.frame(batch), [Key::End]);
    let draft = window.app.editor.as_ref().expect("End adjusts the caret without committing the cell");
    assert_eq!(draft.caret, 6);
    window.frame(vec![Event::Text("!".into())]);
    window.frame(key(Key::Enter));
    for _ in 0..4 {
        window.frame(vec![]);
    }
    let sheet = window.app.session.doc().unwrap().wb.active().unwrap();
    assert_eq!(sheet.value(CellRef::new(0, 0)), gridcraft_engine::core::Value::text("abcdef!"));
}
