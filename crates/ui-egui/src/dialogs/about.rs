use super::Dialog;

/// Help ▸ About GridCraft: the app, its contributors and the AI models that helped. The credits
/// are compiled in (`crate::credits`, docs/contributors.md).
pub(super) fn about(ui: &mut egui::Ui, d: &mut Dialog) {
    ui.horizontal(|ui| {
        for tab in ["About", "Contributors", "Models"] {
            if ui.selectable_label(d.tab == tab, tab).clicked() {
                d.tab = tab.to_string();
            }
        }
    });
    ui.separator();
    match d.tab.as_str() {
        "Contributors" => crate::credits::contributors_ui(ui),
        "Models" => crate::credits::models_ui(ui),
        _ => {
            ui.heading(if crate::channel::current() == crate::channel::Channel::NightlyV1 { "Aha Lattice Nightly" } else { "Aha Lattice" });
            ui.label(format!("Version {}", crate::channel::version()));
            if let Some(commit) = crate::channel::commit() {
                ui.label(egui::RichText::new(format!("Built from {commit}")).small());
            }
            ui.add_space(4.0);
            ui.label("A clean-room, open-source, Rust-native spreadsheet. An independent Aha Studio fork of GridCraft.");
            ui.label("MIT OR Apache-2.0. © ArtCraft Team and the GridCraft contributors.");
            ui.hyperlink_to("Original GridCraft website", "https://getartcraft.com/apps/gridcraft");
            ui.hyperlink_to("Original GridCraft source", "https://github.com/storytold/gridcraft");
        }
    }
}
