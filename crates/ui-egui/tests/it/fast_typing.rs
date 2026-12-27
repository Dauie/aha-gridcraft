//! Fast typing keeps every key: a slow frame brings several keystrokes at once, and a key that
//! opens or closes the cell editor must not swallow the ones that follow it.
use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput, Rect, pos2, vec2};
use gridcraft_engine::Session;
use gridcraft_engine::core::CellRef;
use gridcraft_ui_egui::SheetApp;
use serde_json::json;

fn frame(ctx: &Context, app: &mut SheetApp, events: Vec<Event>) {
    let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))), events, ..Default::default() };
    app.raw_input_hook(ctx, &mut raw);
    let mut output = ctx.run_ui(raw, |ui| {
        let ctx = ui.ctx().clone();
        app.logic(&ctx);
        app.ui(ui);
    });
    output.textures_delta.clear();
}

fn started() -> (Context, SheetApp) {
    let ctx = Context::default();
    gridcraft_ui_egui::framework::install_headless(&ctx);
    let mut session = Session::new();
    session.new_workbook();
    let mut app = crate::common::app(session);
    for _ in 0..4 {
        frame(&ctx, &mut app, Vec::new());
    }
    (ctx, app)
}

fn key(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }
}

/// The events of typing `text`: `\n` is Enter, `\t` Tab, `<` Backspace, `>` the right arrow and
/// `^` Shift+Enter. The browser's canvas sends a letter's text before its key, every other source
/// after it.
fn typed(text: &str, text_first: bool) -> Vec<Vec<Event>> {
    text.chars()
        .map(|c| {
            let press = |k: Key| vec![key(k, true, Modifiers::NONE), key(k, false, Modifiers::NONE)];
            match c {
                '\n' => press(Key::Enter),
                '\t' => press(Key::Tab),
                '<' => press(Key::Backspace),
                '>' => press(Key::ArrowRight),
                '^' => vec![
                    Event::ModifiersChanged(Modifiers::SHIFT),
                    key(Key::Enter, true, Modifiers::SHIFT),
                    key(Key::Enter, false, Modifiers::SHIFT),
                    Event::ModifiersChanged(Modifiers::NONE),
                ],
                _ => {
                    let letter = Event::Text(c.to_string());
                    let Some(k) = Key::from_name(&c.to_string()) else { return vec![letter] };
                    let (down, up) = (key(k, true, Modifiers::NONE), key(k, false, Modifiers::NONE));
                    if text_first { vec![letter, down, up] } else { vec![down, letter, up] }
                }
            }
        })
        .collect()
}

/// What `cells` hold after typing `text` from A1 with `per_frame` keystrokes in each frame. A text with
/// spaces is typed on a sheet whose A1:A3 are unchecked checkboxes.
fn cells_after(text: &str, per_frame: usize, text_first: bool, cells: &[&str]) -> Vec<String> {
    let (ctx, mut app) = started();
    if text.contains(' ') {
        app.run("range.setValues", json!({"range": "A1:A3", "values": [[false], [false], [false]]})).unwrap();
        app.run("insert.checkbox", json!({"range": "A1:A3"})).unwrap();
        app.run("selection.set", json!({"range": "A1"})).unwrap();
        frame(&ctx, &mut app, Vec::new());
    }
    for strokes in typed(text, text_first).chunks(per_frame) {
        frame(&ctx, &mut app, strokes.concat());
    }
    for _ in 0..60 {
        frame(&ctx, &mut app, Vec::new());
    }
    assert!(app.editor.is_none(), "{text:?}: every entry was finished");
    let workbook = &app.session.active().unwrap().wb;
    cells.iter().map(|c| gridcraft_engine::display::edit_text(workbook, workbook.active().unwrap(), CellRef::parse(c).unwrap())).collect()
}

/// Checks `text` at every speed, from one keystroke in a frame to all of them in one.
fn check(text: &str, expected: &[(&str, &str)]) {
    let (cells, values): (Vec<&str>, Vec<&str>) = expected.iter().copied().unzip();
    for per_frame in [1, 2, 3, 5, 100] {
        for text_first in [false, true] {
            assert_eq!(cells_after(text, per_frame, text_first, &cells), values, "{text:?}, {per_frame} in a frame, text first: {text_first}");
        }
    }
}

#[test]
fn numbers_and_a_formula_down_a_column() {
    check("12\n30\n=1+2\n", &[("A1", "12"), ("A2", "30"), ("A3", "=1+2"), ("A4", "")]);
}

#[test]
fn entries_along_a_row() {
    check("12\t345\t6>78>9\n", &[("A1", "12"), ("B1", "345"), ("C1", "6"), ("D1", "78"), ("E1", "9")]);
}

#[test]
fn single_letters_with_an_arrow_or_tab_right_after_each() {
    check("1>2>3\n", &[("A1", "1"), ("B1", "2"), ("C1", "3")]);
    check("1\t2\t3\n", &[("A1", "1"), ("B1", "2"), ("C1", "3")]);
}

#[test]
fn backspace_takes_back_the_letter_before_it() {
    check("129<<34\n5<67\n", &[("A1", "134"), ("A2", "67")]);
}

#[test]
fn a_space_toggles_each_checkbox_and_never_writes_over_it() {
    check(" \n  \n \n7\n", &[("A1", "TRUE"), ("A2", "FALSE"), ("A3", "TRUE"), ("A4", "7")]);
}

#[test]
fn shift_enter_goes_up() {
    check("1\n2^3\n", &[("A1", "3"), ("A2", "2")]);
}

#[test]
fn typing_right_after_a_click_goes_to_the_clicked_cell() {
    let (ctx, mut app) = started();
    let click = |pressed| Event::PointerButton { pos: pos2(500.0, 500.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    let mut events = vec![Event::PointerMoved(pos2(500.0, 500.0)), click(true), click(false)];
    events.extend(typed("12\n30\n", false).concat());
    frame(&ctx, &mut app, events);
    for _ in 0..60 {
        frame(&ctx, &mut app, Vec::new());
    }
    let document = app.session.active().unwrap();
    let below = document.selection.active;
    assert!(below.row > 2 && below.col > 0, "the click selected a cell away from A1, now at {}", below.a1());
    let text = |up| gridcraft_engine::display::edit_text(&document.wb, document.wb.active().unwrap(), CellRef::new(below.row - up, below.col));
    assert_eq!((text(2), text(1)), ("12".to_string(), "30".to_string()));
}
