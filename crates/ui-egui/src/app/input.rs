use super::keystrokes::Place;
use super::{SheetApp, control};

/// The host portion handed out by typing and the finished output at `synthetic_injected_at_pass`.
pub(crate) struct SyntheticHandoff {
    viewport: egui::ViewportId,
    paced: Vec<egui::Event>,
    prefix: Vec<egui::Event>,
}

impl SheetApp {
    /// Records capture geometry from the fresh raw frame, then offers exactly one pending synthetic batch and tracks whether it was applied.
    pub fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Capture geometry from this frame's real input before any synthetic event is added. This
        // runs on every native frame, including hidden/minimized logic-only ticks, so a resize,
        // DPI/zoom change, Wayland frame without `inner_rect`, or minimize/restore is recorded
        // even though egui's last UI pass still describes the old layout.
        let geometry = control::CaptureGeometry::from_raw_input(raw, ctx);
        control::note_capture_geometry(self, geometry);
        self.capture_geometry_from_raw = true;
        let pass = ctx.cumulative_pass_nr();
        // A hidden tick can give us back our own output before any pass runs. Only an intact
        // prefix in that window and pass identifies the batch; equal events elsewhere are new.
        let replay = self.synthetic_handoff.take().filter(|given| {
            self.synthetic_pending && self.synthetic_injected_at_pass == Some(pass)
                && given.viewport == raw.viewport_id && raw.events.starts_with(&given.prefix)
        });
        if let Some(given) = &replay {
            // Linux wheel normalization can insert an End into the host portion too. The pacer
            // must get its own prefix, not the normalized events or the synthetic batch.
            raw.events.splice(..given.prefix.len(), given.paced.iter().cloned());
        }
        // Fast typing: at most one key that opens, closes or leaves a cell in each frame.
        let place = match &self.editor {
            Some(editor) if editor.enter_mode => Place::Entry,
            // A click can open the formula bar before its TextEdit takes the keyboard.
            // Python's code editor takes focus before reading input in its own pass.
            Some(editor) if editor.from_formula_bar && !editor.python => Place::of(ctx),
            Some(_) => Place::Field,
            None if self.text_box_editor.is_some() => Place::Field,
            None => match Place::of(ctx) {
                Place::Keys => Place::Cells,
                field => field,
            },
        };
        self.keystrokes.hand_over(ctx, raw, place);
        if let Some(given) = replay {
            let paced = raw.events.clone();
            let n = if raw.events.starts_with(&given.paced) { given.paced.len() } else { 0 };
            // Restore the finished prefix once. Only fresh host events that were delivered, not
            // events in the retained prefix, should go through wheel normalization here.
            raw.events.drain(..n);
            if cfg!(all(unix, not(target_vendor = "apple"))) && !raw.events.is_empty() {
                crate::grid::end_stuck_ctrl_wheel(&mut raw.events, &mut self.ctrl_wheel);
            }
            raw.events.splice(..0, given.prefix);
            self.synthetic_handoff = Some(SyntheticHandoff { viewport: raw.viewport_id, paced, prefix: raw.events.clone() });
            return;
        }
        // One unapplied gesture step at a time. eframe retains an unconsumed `RawInput` for the
        // next pass and for a hidden logic-only tick, so the batch is offered once and survives
        // until a `ui` pass applies it (which pops it). Press and release stay distinct batches.
        //
        // A completed egui pass may have consumed the injected events without applying them: the
        // font gate returns before input handling, but `begin_pass` has already taken the events.
        // `cumulative_pass_nr` only advances when a pass ends, so a newer value with the batch
        // still pending means exactly that, and the step is offered again for the next real pass.
        let offer_batch = !self.synthetic_pending || self.synthetic_injected_at_pass.is_some_and(|injected| pass > injected);
        let batch = if offer_batch && let Some(batch) = self.synthetic.front() {
            self.synthetic_pending = true;
            self.synthetic_injected_at_pass = Some(pass);
            Some((raw.events.clone(), batch.clone()))
        } else {
            None
        };
        // Wayland never ends a wheel touch, so egui would keep an earlier Ctrl+wheel's Ctrl (#2213).
        // Normalize the two portions in order so any wheel end added for the batch stays in its span.
        if cfg!(all(unix, not(target_vendor = "apple"))) {
            crate::grid::end_stuck_ctrl_wheel(&mut raw.events, &mut self.ctrl_wheel);
        }
        if let Some((paced, mut batch)) = batch.filter(|(_, batch)| !batch.is_empty()) {
            if cfg!(all(unix, not(target_vendor = "apple"))) {
                crate::grid::end_stuck_ctrl_wheel(&mut batch, &mut self.ctrl_wheel);
            }
            raw.events.append(&mut batch);
            self.synthetic_handoff = Some(SyntheticHandoff { viewport: raw.viewport_id, paced, prefix: raw.events.clone() });
        }
    }
}

#[cfg(test)]
#[path = "fast_typing_tests.rs"]
mod tests;
