use craft_ui::shell::embed::CloseDecision;
use gridcraft_engine::cmd::file::{SaveLosses, save_bytes_losses, save_losses, xlsx_save_losses};

use super::{AfterSave, Json, PendingSave, SaveAnswer, SaveLossAnswer, SaveRequest, SheetApp, json};
use crate::{BrowserWrite, BrowserWriteOutcome, state::PendingBrowserWrite};

impl SheetApp {
    /// The root window was asked to close (the close button, Alt+F4, the OS quitting the app): whether it closes
    /// now. A running print job holds it. With a native window per workbook the close is that window's
    /// ([`crate::doc_windows`]) unless the app is quitting. Otherwise unsaved changes hold it while they are asked
    /// about.
    pub fn close_decision(&mut self, ctx: &egui::Context) -> CloseDecision {
        if self.printing.busy() {
            return CloseDecision::Hold;
        }
        if self.browser_write_pending() {
            self.browser_quit_waiting = true;
            return CloseDecision::Hold;
        }
        if self.allow_close {
            return CloseDecision::Close;
        }
        if self.native_windows {
            return CloseDecision::Hold;
        }
        // A cell still being edited is part of the workbook, as for File › Close.
        if !self.commit_edit(0, 0, false, false) {
            return CloseDecision::Hold;
        }
        // The macro step editor asks about its own unsaved steps and debug run first; once it has
        // closed, the window close goes on.
        if self.dialog.as_ref().is_some_and(|d| d.name == "macroEditor") {
            crate::macro_editor::request_close(self, true);
            return CloseDecision::Hold;
        }
        if !self.session.documents().iter().any(|d| d.is_dirty()) {
            return CloseDecision::Close;
        }
        match self.dialog.as_mut() {
            // Already asking about a workbook (File › Close): answering it now goes on to quit.
            Some(d) if d.name() == "saveChanges" => {
                d.values.insert("quit".into(), json!(true));
            }
            _ => self.continue_quit(ctx),
        }
        CloseDecision::Hold
    }

    /// Asks about the next unsaved workbook before quitting, in its window, or closes the app
    /// once none is left.
    pub(crate) fn continue_quit(&mut self, ctx: &egui::Context) {
        if self.browser_write_pending() {
            self.browser_quit_waiting = true;
            return;
        }
        let dirty = self.session.documents().iter().find(|d| d.is_dirty()).map(|d| d.uid);
        match dirty.and_then(|uid| self.session.doc_window(uid)) {
            Some(window) => {
                // Its window comes forward (the native window too: see `doc_windows`).
                self.enter_window(window);
                let title = self.session.active().map(|d| d.display_title()).unwrap_or_default();
                self.open_dialog("saveChanges", json!({"title": title, "quit": true}));
                self.bring_forward = true;
            }
            None => {
                self.allow_close = true;
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            }
        }
    }

    /// Answers the Save Changes question about the active workbook (its buttons). While quitting,
    /// the next unsaved workbook is asked about once this one is answered; Cancel stops the quit.
    /// Returns whether the question is settled: Save keeps it open when the cell being edited
    /// can't be entered.
    pub fn answer_save_changes(&mut self, answer: SaveAnswer, quitting: bool, ctx: &egui::Context) -> bool {
        if self.browser_write_pending() && !matches!(answer, SaveAnswer::Cancel) {
            return false;
        }
        match answer {
            SaveAnswer::Cancel => {}
            SaveAnswer::DontSave => {
                self.run_or_alert("file.close", json!({"force": true, "document": true}));
                if quitting {
                    self.continue_quit(ctx);
                }
            }
            SaveAnswer::Save => {
                // File operations include the cell still being edited, as File › Save does.
                if !self.commit_edit(0, 0, false, false) {
                    return false;
                }
                let request = SaveRequest::Command { id: "file.save".into(), params: json!({}) };
                self.save_then(request, AfterSave { close: true, quit: quitting }, ctx);
            }
        }
        true
    }

    fn close_if_saved(&mut self, quitting: bool, ctx: &egui::Context) {
        if self.session.active().is_some_and(|x| !x.is_dirty()) {
            self.run_or_alert("file.close", json!({"force": true, "document": true}));
            if quitting {
                self.continue_quit(ctx);
            }
        }
    }

    /// Runs a save and then `after`. When the save (or the Save As it leads to) has to ask what it
    /// may lose, the question takes `after` along and the answer goes on with it.
    fn save_then(&mut self, request: SaveRequest, after: AfterSave, ctx: &egui::Context) {
        self.after_save = Some(after);
        match request {
            SaveRequest::Command { id, params } => self.run_or_alert(&id, params),
            SaveRequest::Download { save_as } => {
                if !self.hold_save(SaveRequest::Download { save_as }) {
                    self.download_workbook("xlsx", save_as);
                }
            }
        }
        if let Some(after) = self.after_save.take()
            && after.close
        {
            self.close_if_saved(after.quit, ctx);
        }
    }

    /// Holds back a save that would lose something the user hasn't agreed to losing, and asks.
    /// Returns whether it was held: the answer runs it ([`Self::answer_save_loss`]).
    pub(super) fn hold_save(&mut self, request: SaveRequest) -> bool {
        let losses = self.save_losses_to_ask(&request);
        let Some(doc) = self.session.active().map(|d| d.uid).filter(|_| !losses.is_empty()) else { return false };
        let destination = self.save_destination(&request);
        let pending = PendingSave { doc, request, destination, losses, after: self.after_save.take().unwrap_or_default() };
        if let Err(e) = self.commit_text_box_edit() {
            self.message = Some(("Text Box".into(), super::clean_error(&e)));
        } else {
            self.replace_dialog(|_| Some(crate::dialogs::Dialog::save_loss(pending)));
        }
        true
    }

    /// The file a held save writes when it names none: the active workbook's own file.
    fn save_destination(&self, request: &SaveRequest) -> Option<String> {
        match request {
            SaveRequest::Command { id, params } if id == "file.save" && params.get("path").is_none() => {
                self.session.active().and_then(|d| d.browser_save_suggestion.clone().or_else(|| d.path.clone()))
            }
            _ => None,
        }
    }

    pub(super) fn browser_workbook_format(&self, id: &str, requested_name: Option<&str>) -> String {
        if let Some(name) = requested_name {
            return std::path::Path::new(name).extension().and_then(|ext| ext.to_str()).unwrap_or("xlsx").to_ascii_lowercase();
        }
        if id == "file.save" && self.session.active().is_some_and(|d| {
            d.browser_save_suggestion.as_deref().or(d.path.as_deref()).is_some_and(|path| path.to_ascii_lowercase().ends_with(".json"))
        }) {
            "json".into()
        } else {
            "xlsx".into()
        }
    }

    /// What the save would lose, unless the user already agreed to exactly that for this document.
    pub(super) fn save_losses_to_ask(&self, request: &SaveRequest) -> SaveLosses {
        let losses = match request {
            SaveRequest::Command { id, params } if self.services.write_browser.is_some() => {
                let name = params.get("path").and_then(Json::as_str).and_then(|path| std::path::Path::new(path).file_name()?.to_str());
                save_bytes_losses(&self.session, &self.browser_workbook_format(id, name))
            }
            SaveRequest::Command { id, params } => save_losses(&self.session, id, params),
            SaveRequest::Download { .. } => xlsx_save_losses(&self.session),
        };
        let agreed = self.session.active().and_then(|d| self.accepted_losses.get(&d.uid));
        if agreed == Some(&losses) { SaveLosses::default() } else { losses }
    }

    /// Answers the question [`Self::hold_save`] asked. Returns whether it is settled: a cancelled
    /// file picker keeps it open.
    pub(crate) fn answer_save_loss(&mut self, answer: SaveLossAnswer, pending: PendingSave, ctx: &egui::Context) -> bool {
        if answer == SaveLossAnswer::Cancel {
            return true;
        }
        // The question stays in its window, so its workbook is the active one; should another be,
        // nothing is saved that the user wasn't asked about.
        if self.session.active().map(|d| d.uid) != Some(pending.doc) {
            self.message = Some(("Aha Lattice".into(), "The workbook this question was about is no longer in front, so nothing was saved.".into()));
            return true;
        }
        match answer {
            SaveLossAnswer::Cancel => {}
            // The workbook's file changed while the question was open (a Save As through
            // automation): the save is asked about again for the file it would write now.
            SaveLossAnswer::Anyway if self.save_destination(&pending.request) != pending.destination => {
                self.save_then(pending.request, pending.after, ctx);
            }
            SaveLossAnswer::Anyway => {
                self.accepted_losses.insert(pending.doc, pending.losses);
                self.save_then(pending.request, pending.after, ctx);
            }
            SaveLossAnswer::Json => {
                let title = self.session.active().map(|d| d.display_title()).unwrap_or_else(|| "Book1".into());
                let name = std::path::Path::new(&title).with_extension("json").to_string_lossy().into_owned();
                if let Some(pick) = &self.services.pick_save {
                    let Some(path) = pick(&name) else { return false };
                    // The picked name is kept (the picker asked about replacing that file): another
                    // type goes by its extension, and asks again if it loses something.
                    let path = if std::path::Path::new(&path).extension().is_none() { format!("{path}.json") } else { path };
                    self.save_then(SaveRequest::Command { id: "file.save".into(), params: json!({"path": path}) }, pending.after, ctx);
                } else if self.services.write_browser.is_some() {
                    self.save_then(SaveRequest::Command { id: "file.saveAs".into(), params: json!({"path": name}) }, pending.after, ctx);
                } else if self.has_web_delivery() {
                    self.after_save = Some(pending.after);
                    self.download_workbook("json", true);
                    if let Some(after) = self.after_save.take()
                        && after.close
                    {
                        self.close_if_saved(after.quit, ctx);
                    }
                } else {
                    self.message =
                        Some(("Aha Lattice".into(), "Saving under another name needs a file picker, which this window doesn't have.".into()));
                    return false;
                }
            }
        }
        true
    }

    /// Hands the workbook, encoded as `format`, to the browser.
    pub(super) fn download_workbook(&mut self, format: &str, save_as: bool) {
        if let Err(error) = self.send_workbook_web(format, save_as, None) {
            self.alert(error);
        }
    }

    pub(super) fn send_workbook_web(&mut self, format: &str, save_as: bool, requested_name: Option<&str>) -> Result<(), String> {
        let r = self.run("file.saveBytes", json!({"format": format}))?;
        let name = r.get("name").and_then(Json::as_str).unwrap_or("Book.xlsx");
        let bytes = r.get("base64").and_then(Json::as_str).and_then(gridcraft_engine::io::base64_decode).ok_or("No workbook bytes to save")?;
        if self.services.write_browser.is_some() {
            // CSV and web pages are export copies, not saved workbook snapshots.
            let doc = self.session.active().filter(|_| matches!(format, "xlsx" | "json"));
            let suggestion = doc.and_then(|d| {
                d.browser_save_suggestion.as_deref().or(d.path.as_deref())
                    .and_then(|path| std::path::Path::new(path).file_name()?.to_str())
                    .filter(|name| std::path::Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(format)))
            });
            let name = requested_name.or(suggestion).unwrap_or(name);
            let name = if std::path::Path::new(name).extension().is_none() { format!("{name}.{format}") } else { name.to_owned() };
            let snapshot = doc.map(|d| (d.uid, d.wb.clone()));
            self.submit_browser_write(name, bytes, snapshot, save_as);
        } else if let Some(deliver) = self.services.host_save_as.as_ref().filter(|_| save_as).or(self.services.download.as_ref()) {
            deliver(name, &bytes);
        }
        Ok(())
    }

    pub(crate) fn has_web_delivery(&self) -> bool {
        self.services.write_browser.is_some() || self.services.download.is_some()
    }

    pub(crate) fn send_web_copy(&mut self, name: String, bytes: Vec<u8>) -> bool {
        if self.services.write_browser.is_some() {
            self.submit_browser_write(name, bytes, None, false);
            true
        } else if let Some(deliver) = self.services.download.as_ref() {
            deliver(&name, &bytes);
            true
        } else {
            false
        }
    }

    fn submit_browser_write(&mut self, name: String, bytes: Vec<u8>, snapshot: Option<(u64, std::sync::Arc<gridcraft_engine::model::Workbook>)>, save_as: bool) {
        let Some(write) = &self.services.write_browser else { return };
        self.browser_ticket += 1;
        let ticket = self.browser_ticket;
        let document = snapshot.as_ref().map(|(uid, _)| *uid);
        let after = if document.is_some() { self.after_save.take() } else { None };
        self.browser_writes.push(PendingBrowserWrite { ticket, snapshot, after });
        write(BrowserWrite { ticket, name, bytes, document, save_as });
    }

    pub fn browser_write_pending(&self) -> bool {
        !self.browser_writes.is_empty()
    }

    /// Apply the exact ticket results before reevaluating any close. Copies may displace a saved
    /// workbook, but can never make their source saved or adopt the file they wrote.
    pub fn take_browser_write_results(&mut self, ctx: &egui::Context) {
        let Some(results) = &self.services.browser_write_results else { return };
        let results = std::mem::take(&mut *results.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for (ticket, outcome) in results {
            let Some(index) = self.browser_writes.iter().position(|write| write.ticket == ticket) else { continue };
            let PendingBrowserWrite { snapshot, after, .. } = self.browser_writes.swap_remove(index);
            let uid = snapshot.as_ref().map(|(uid, _)| *uid);
            let success = match outcome {
                BrowserWriteOutcome::File { name, suggested_name, displaced } => {
                    if let Some(uid) = displaced {
                        self.session.mark_browser_file_replaced(uid);
                    }
                    if let Some((uid, workbook)) = snapshot {
                        let pending = self.browser_writes.iter_mut().filter_map(|write| {
                            let (owner, snapshot) = write.snapshot.as_mut()?;
                            (*owner == uid).then_some(snapshot)
                        });
                        self.session.mark_browser_file_saved(uid, workbook, name, suggested_name, pending);
                    }
                    true
                }
                BrowserWriteOutcome::Downloaded(name) => {
                    if let Some((uid, workbook)) = snapshot {
                        self.session.mark_browser_download(uid, workbook, name);
                    }
                    true
                }
                BrowserWriteOutcome::Cancelled => false,
                BrowserWriteOutcome::Failed(error) => { self.alert(error); false }
            };
            if success && let (Some(uid), Some(after)) = (uid, after) && after.close {
                self.browser_saved_closes.push((uid, after));
            }
        }
        if self.browser_write_pending() {
            return;
        }
        let mut quit = std::mem::take(&mut self.browser_quit_waiting);
        for (uid, after) in std::mem::take(&mut self.browser_saved_closes) {
            let Some(window) = self.session.doc_window(uid) else { continue };
            self.enter_window(window);
            if self.settle_drafts().is_err() {
                return;
            }
            if self.session.active().is_some_and(|d| d.uid == uid && !d.is_dirty()) {
                self.run_or_alert("file.close", json!({"force": true, "document": true}));
            } else if !after.quit {
                self.open_dialog("saveChanges", json!({"title": self.session.active().map(|d| d.display_title()).unwrap_or_default(), "quit": false}));
            }
            quit |= after.quit;
        }
        if let Some((window, params)) = self.browser_close_waiting.take()
            && self.session.window(window).is_some()
        {
            self.enter_window(window);
            self.run_or_alert("file.close", params);
        }
        if quit { self.request_quit(ctx); }
    }

    /// Whether leaving now might lose a workbook: pending writes, unsaved work or a live draft.
    pub fn has_unsaved_work(&self) -> bool {
        self.browser_write_pending() || self.editor.is_some() || self.text_box_editor.is_some() || self.session.documents().iter().any(|d| d.is_dirty())
    }

    /// Quit (the macOS app menu, ⌘Q): commits every window's cell draft as Enter would, lets the
    /// macro step editor ask about its unsaved steps, then asks about each unsaved workbook in its
    /// window; Cancel on any of them stops the quit. A draft its
    /// workbook refuses stops the quit too, with its window in front and the reason shown.
    pub fn request_quit(&mut self, ctx: &egui::Context) {
        if self.browser_write_pending() {
            self.browser_quit_waiting = true;
            return;
        }
        while let Some(window) = self.parked_window_with_draft() {
            self.enter_window(window);
            if self.settle_drafts().is_err() {
                return;
            }
        }
        if self.settle_drafts().is_err() {
            return;
        }
        // The macro step editor asks about its own unsaved steps and debug run first, as for the
        // window's close button, in the window it is shown in; once it has closed, the quit goes
        // on, and Cancel stops it.
        if let Some(window) = self.window_with_dialog("macroEditor") {
            if self.ui_window() != Some(window) {
                self.enter_window(window);
            }
            crate::macro_editor::request_close(self, true);
            return;
        }
        if let Some(d) = self.dialog.as_mut().filter(|d| d.name() == "saveChanges") {
            // Already asking about a workbook (File › Close): answering it goes on to quit.
            d.values.insert("quit".into(), json!(true));
            return;
        }
        self.continue_quit(ctx);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A workbook as the browser shell runs it: downloads are kept, and the test plays the browser's answer.
    type BrowserRequests = std::sync::Arc<std::sync::Mutex<Vec<BrowserWrite>>>;

    fn browser_app() -> (SheetApp, crate::BrowserWriteResults, BrowserRequests) {
        let (results, files) = (crate::BrowserWriteResults::default(), BrowserRequests::default());
        let sink = files.clone();
        let services = crate::Services {
            write_browser: Some(Box::new(move |write| sink.lock().unwrap().push(write))),
            browser_write_results: Some(results.clone()),
            ..Default::default()
        };
        let mut session = gridcraft_engine::Session::new();
        session.new_workbook();
        (SheetApp::new(session, services), results, files)
    }

    #[test]
    fn a_download_saves_the_workbook_only_once_the_browser_stored_it() {
        let (mut app, results, files) = browser_app();
        app.run("cell.set", json!({"cell": "A1", "value": "7"})).unwrap();
        assert!(app.has_unsaved_work());
        // The person closes the browser's save dialog without saving.
        app.download_workbook("xlsx", false);
        let ctx = egui::Context::default();
        let complete = |app: &mut SheetApp, outcome| {
            let ticket = files.lock().unwrap().last().unwrap().ticket;
            results.lock().unwrap().push((ticket, outcome));
            app.take_browser_write_results(&ctx);
        };
        assert!(app.has_unsaved_work(), "nothing is known about the file yet");
        complete(&mut app, BrowserWriteOutcome::Cancelled);
        assert!(app.has_unsaved_work(), "a cancelled save leaves the workbook unsaved");
        // A copy in another format is not the workbook, even when it is stored.
        app.download_workbook("csv", false);
        complete(&mut app, BrowserWriteOutcome::Downloaded("Book1.csv".into()));
        assert!(app.has_unsaved_work());
        // Stored, but changed while the dialog was open: the change is still unsaved.
        app.download_workbook("xlsx", false);
        app.run("cell.set", json!({"cell": "A2", "value": "8"})).unwrap();
        complete(&mut app, BrowserWriteOutcome::Downloaded("Book1.xlsx".into()));
        assert!(app.has_unsaved_work());
        app.download_workbook("xlsx", false);
        complete(&mut app, BrowserWriteOutcome::Downloaded("Book1.xlsx".into()));
        assert!(!app.has_unsaved_work());
    }

    /// File › Close, then Save: a browser that takes the download at once lets the workbook close.
    #[test]
    fn closing_with_save_closes_a_workbook_the_browser_stored() {
        let (mut app, results, files) = browser_app();
        app.run("cell.set", json!({"cell": "A1", "value": "7"})).unwrap();
        let open = app.session.documents().len();
        let ctx = egui::Context::default();
        app.save_then(SaveRequest::Download { save_as: false }, AfterSave { close: true, quit: false }, &ctx);
        assert_eq!(app.session.documents().len(), open);
        let ticket = files.lock().unwrap().last().unwrap().ticket;
        results.lock().unwrap().push((ticket, BrowserWriteOutcome::Downloaded("Book1.xlsx".into())));
        app.take_browser_write_results(&ctx);
        assert_eq!(app.session.documents().len(), open - 1);
    }

    #[test]
    fn a_cancelled_second_save_does_not_settle_a_same_named_first_save() {
        let (mut app, results, files) = browser_app();
        let ctx = egui::Context::default();
        app.run("cell.set", json!({"cell": "A1", "value": "first"})).unwrap();
        app.download_workbook("xlsx", false);
        app.run("cell.set", json!({"cell": "A1", "value": "second"})).unwrap();
        app.download_workbook("xlsx", false);
        let requests = files.lock().unwrap();
        assert_eq!(requests[0].name, requests[1].name);
        let (first, second) = (requests[0].ticket, requests[1].ticket);
        drop(requests);
        results.lock().unwrap().push((second, BrowserWriteOutcome::Cancelled));
        app.take_browser_write_results(&ctx);
        assert!(app.browser_write_pending());
        results.lock().unwrap().push((first, BrowserWriteOutcome::File { name: "actual.bin".into(), suggested_name: Some("Book1.xlsx".into()), displaced: None }));
        app.take_browser_write_results(&ctx);
        let document = app.session.active().unwrap();
        assert!(document.is_dirty(), "the second snapshot never reached a file");
        assert_eq!(document.path.as_deref(), Some("actual.bin"));
        app.run("file.save", json!({})).unwrap();
        assert_eq!(files.lock().unwrap().last().unwrap().name, "Book1.xlsx");
    }

    #[test]
    fn a_picked_copy_displaces_the_clean_workbook_waiting_to_quit() {
        let (mut app, results, files) = browser_app();
        let ctx = egui::Context::default();
        let uid = app.session.active().unwrap().uid;
        app.download_workbook("xlsx", false);
        let ticket = files.lock().unwrap().last().unwrap().ticket;
        results.lock().unwrap().push((ticket, BrowserWriteOutcome::File { name: "Book1.xlsx".into(), suggested_name: None, displaced: None }));
        app.take_browser_write_results(&ctx);
        assert!(!app.has_unsaved_work());
        assert!(app.send_web_copy("Book1.xlsx".into(), vec![1, 2, 3]));
        app.request_quit(&ctx);
        assert!(!app.allow_close);
        let requests = files.lock().unwrap();
        let copy = requests.last().unwrap();
        assert_eq!(copy.document, None);
        results.lock().unwrap().push((copy.ticket, BrowserWriteOutcome::File { name: copy.name.clone(), suggested_name: None, displaced: Some(uid) }));
        drop(requests);
        app.take_browser_write_results(&ctx);
        assert!(app.session.active().unwrap().is_dirty());
        assert!(!app.allow_close);
        assert_eq!(app.dialog.as_ref().map(|d| d.name()), Some("saveChanges"));
    }

    #[test]
    fn close_and_leave_wait_for_a_save_even_after_undo_to_clean() {
        let (mut app, results, files) = browser_app();
        let ctx = egui::Context::default();
        app.run("cell.set", json!({"cell": "A1", "value": "changed"})).unwrap();
        app.download_workbook("xlsx", false);
        app.run("edit.undo", json!({})).unwrap();
        assert!(!app.session.active().unwrap().is_dirty());
        assert!(app.has_unsaved_work(), "the pending request makes the tab unsafe to leave");
        assert!(app.run("file.close", json!({"force": true})).is_err());
        app.run_or_alert("file.close", json!({}));
        assert_eq!(app.session.documents().len(), 1);
        let ticket = files.lock().unwrap().last().unwrap().ticket;
        results.lock().unwrap().push((ticket, BrowserWriteOutcome::Downloaded("Book1.xlsx".into())));
        app.take_browser_write_results(&ctx);
        assert_eq!(app.session.documents().len(), 1);
        assert_eq!(app.dialog.as_ref().map(|d| d.name()), Some("saveChanges"));
    }

    #[test]
    fn opening_another_workbook_keeps_a_pending_save_and_its_undone_workbook() {
        let (mut app, results, files) = browser_app();
        let original = app.session.doc().unwrap().uid;
        let empty_book = app.run("file.saveBytes", json!({"format": "xlsx"})).unwrap();
        app.run("cell.set", json!({"cell": "A1", "input": "changed"})).unwrap();
        app.download_workbook("xlsx", false);
        app.run("edit.undo", json!({})).unwrap();
        let doc = app.session.doc().unwrap();
        assert!(!doc.is_dirty() && !doc.redo.is_empty() && doc.path.is_none());
        app.run("file.open", json!({"name": "other.xlsx", "base64": empty_book["base64"]})).unwrap();
        assert_eq!(app.session.documents().len(), 2);
        let ticket = files.lock().unwrap().last().unwrap().ticket;
        results.lock().unwrap().push((ticket, BrowserWriteOutcome::File { name: "original.xlsx".into(), suggested_name: None, displaced: None }));
        app.take_browser_write_results(&egui::Context::default());
        let doc = app.session.documents().iter().find(|doc| doc.uid == original).unwrap();
        assert!(doc.is_dirty() && !doc.redo.is_empty(), "the live undone state is not the state the save wrote");
        assert_eq!(doc.path.as_deref(), Some("original.xlsx"));
    }

    #[test]
    fn browser_save_as_json_asks_before_omitting_an_unsupported_chart_sheet() {
        use gridcraft_engine::model::{Workbook, preserved::{Preserved, PreservedPart, PreservedRel, PreservedSheet}};
        use std::sync::Arc;

        let office = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        let mut source = Workbook::new();
        let mut charts = Preserved::default();
        charts.sheets.push(PreservedSheet { name: "Omitted".into(), before: 1, rel_id: "chart1".into(), sheet_id: 2, ..Default::default() });
        let target = "xl/chartsheets/sheet1.xml";
        charts.rels.push(PreservedRel { id: "chart1".into(), rel_type: format!("{office}/chartsheet"), target: target.into(), external: false });
        charts.parts.push(PreservedPart {
            name: target.into(),
            content_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.chartsheet+xml".into(),
            data: Arc::from(br#"<chartsheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><extLst><ext uri="urn:example:inert"><future r:id="external"/></ext></extLst></chartsheet>"#.as_slice()),
            rels: vec![PreservedRel { id: "external".into(), rel_type: format!("{office}/externalData"), target: "https://example.invalid/opaque".into(), external: true }],
            ..Default::default()
        });
        source.preserved = Some(Arc::new(charts));
        let bytes = gridcraft_xlsx::write_xlsx(&source).unwrap();
        let (mut app, _, files) = browser_app();
        app.run("file.open", json!({"name": "mixed.xlsx", "base64": gridcraft_engine::io::base64_encode(&bytes)})).unwrap();
        app.run("cell.set", json!({"cell": "A1", "input": "edited"})).unwrap();
        app.run("file.saveAs", json!({"path": "mixed.json"})).unwrap();
        assert!(files.lock().unwrap().is_empty(), "no picker before the JSON loss is answered");
        let pending = app.dialog.as_ref().and_then(|d| d.pending_save()).unwrap();
        assert!(pending.losses.messages().iter().any(|warning| warning.contains("Omitted")));
        app.answer_save_loss(SaveLossAnswer::Anyway, pending, &egui::Context::default());
        assert_eq!(files.lock().unwrap().last().unwrap().name, "mixed.json");
    }

    #[test]
    fn browser_save_as_updates_filename_without_changing_which_snapshot_is_saved() {
        let (mut app, results, files) = browser_app();
        let ctx = egui::Context::default();
        let formula = "=CELL(\"filename\",A1)";
        app.run("cell.set", json!({"cell": "A1", "input": formula})).unwrap();
        app.download_workbook("xlsx", true);
        app.run("cell.set", json!({"cell": "A2", "input": "later"})).unwrap();
        app.download_workbook("xlsx", true);
        let req = files.lock().unwrap();
        let (first, second) = (req[0].ticket, req[1].ticket);
        drop(req);
        results.lock().unwrap().push((first, BrowserWriteOutcome::File { name: "New.bin".into(), suggested_name: Some("Book1.xlsx".into()), displaced: None }));
        app.take_browser_write_results(&ctx);
        assert!(app.session.doc().unwrap().is_dirty());
        let sheet = app.session.doc().unwrap().wb.active().unwrap().name.clone();
        assert_eq!(app.run("formulas.evaluate", json!({"formula": formula})).unwrap(), json!(format!("[New.bin]{sheet}")));
        app.run("edit.undo", json!({})).unwrap();
        assert!(!app.session.doc().unwrap().is_dirty(), "Undo reaches the first saved snapshot");
        app.run("edit.redo", json!({})).unwrap();
        results.lock().unwrap().push((second, BrowserWriteOutcome::File { name: "Later.xlsx".into(), suggested_name: None, displaced: None }));
        app.take_browser_write_results(&ctx);
        assert!(!app.session.doc().unwrap().is_dirty(), "the later pending snapshot kept its identity");
        assert_eq!(app.run("formulas.evaluate", json!({"formula": formula})).unwrap(), json!(format!("[Later.xlsx]{sheet}")));
    }

    /// Save Anyway answers for the workbook that asked: with another one active, nothing is
    /// written and nothing is agreed to for it.
    #[test]
    fn a_save_loss_answer_never_acts_on_another_workbook() {
        let dir = std::env::temp_dir().join(format!("gridcraft-loss-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let mut session = gridcraft_engine::Session::new();
        session.new_workbook();
        let mut app = SheetApp::new(session, crate::Services::default());
        app.run("file.save", json!({"path": at("First.xlsx")})).unwrap();
        app.run("pageLayout.pageSetup", json!({"excluded": true})).unwrap();
        let first = app.session.active().unwrap().uid;
        app.run_or_alert("file.save", json!({}));
        let pending = app.dialog.as_ref().and_then(|d| d.pending_save()).unwrap();
        assert_eq!(pending.doc, first);

        app.run("file.new", json!({})).unwrap();
        app.run("file.save", json!({"path": at("Second.xlsx")})).unwrap();
        app.run("pageLayout.pageSetup", json!({"excluded": true})).unwrap();
        let (second, before) = (app.session.active().unwrap().uid, std::fs::read(at("Second.xlsx")).unwrap());
        assert!(app.answer_save_loss(SaveLossAnswer::Anyway, pending, &egui::Context::default()));
        assert_eq!(std::fs::read(at("Second.xlsx")).unwrap(), before);
        assert!(app.session.active().is_some_and(|d| d.uid == second && d.is_dirty()));
        assert!(!app.accepted_losses.contains_key(&second) && app.message.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// A held Save is about the workbook's file when it asked: should that file change before the
    /// answer, Save Anyway writes neither file and asks again about the new one.
    #[test]
    fn save_anyway_asks_again_when_the_workbooks_file_changed() {
        let dir = std::env::temp_dir().join(format!("gridcraft-loss-moved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let mut session = gridcraft_engine::Session::new();
        session.new_workbook();
        let mut app = SheetApp::new(session, crate::Services::default());
        app.run("file.save", json!({"path": at("First.xlsx")})).unwrap();
        app.run("pageLayout.pageSetup", json!({"excluded": true})).unwrap();
        app.run_or_alert("file.save", json!({}));
        let pending = app.dialog.as_ref().and_then(|d| d.pending_save()).unwrap();

        // While the question is open, automation gives the same workbook another file and changes it.
        app.run("file.saveAs", json!({"path": at("Moved.xlsx")})).unwrap();
        app.run("cell.set", json!({"cell": "A1", "input": "changed"})).unwrap();
        let (first, moved) = (std::fs::read(at("First.xlsx")).unwrap(), std::fs::read(at("Moved.xlsx")).unwrap());
        assert!(app.answer_save_loss(SaveLossAnswer::Anyway, pending, &egui::Context::default()));
        assert_eq!(std::fs::read(at("First.xlsx")).unwrap(), first);
        assert_eq!(std::fs::read(at("Moved.xlsx")).unwrap(), moved);
        assert!(app.session.active().is_some_and(|d| d.is_dirty()));
        let again = app.dialog.as_ref().and_then(|d| d.pending_save()).unwrap();
        assert_eq!(again.destination.as_deref(), Some(at("Moved.xlsx").as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
