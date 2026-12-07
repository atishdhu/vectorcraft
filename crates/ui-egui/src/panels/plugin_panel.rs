//! Panel plug-ins' panels (`"kind": "panel"`, docs/plugins.md › Panels): each installed panel
//! plug-in has a panel of its own, `plugin:<plug-in id>` ([`panel_id`]), that floats, tabs, docks
//! and closes as any panel of the shared docking system. Window › Plug-ins lists them as the Window
//! menu lists the other panels: an item shows its panel, checked while it shows, or hides it
//! (`window.panel {panel, toggle: true}`). `window.pluginPanel {id}` shows one and leaves it be when
//! it shows.
//!
//! The panel draws what the plug-in answered last (`plugin.panelEvent`): its `items`, top to
//! bottom ([`Fields::item`]), with the framework's components. An item of a type this host doesn't
//! know is left out. Closed or hidden, the panel forgets that answer ([`tidy`]). Drawn for the first
//! time since it opened, the panel asks the plug-in what it shows (an `open` event); a button
//! clicked, a checkbox or dropdown changed, a field's text or number committed and a file picked
//! with a file field ([`pick_file`]) are events too, sent with the values of all the panel's fields,
//! and the answer is drawn from then on. A plug-in that asks for selection events (`panelEvents`)
//! is also sent one when the selection changed while its panel shows ([`selection_event`]). A
//! failed event leaves the panel as it was and says why under it. Plug-in text is shown as it is,
//! never translated.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use craft::behavior::Mixed;
use craft::host::{PickKind, PickRequest, Picked};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::notices::Notice;
use craft::ui::pickers::Select;
use craft::ui::sections::Section;
use craft::ui::style::TypeRole;
use craft::ui::text::{NumberField, TextField};
use egui::Ui;
use serde_json::{Map, Value, json};
use vectorcraft_plugins::panel::MAX_FILE;
use vectorcraft_plugins::{Kind, PanelEvent, Plugin, registry};

use crate::VectorcraftApp;
use crate::file_asks::{self, Owner};
use crate::i18n::LangExt as _;
use crate::menus::{Node, named, placeholder};
use crate::state::UiState;

/// What every plug-in panel's id starts with.
pub const PREFIX: &str = "plugin:";

/// Window › Plug-ins while no panel plug-in is installed.
pub const NO_PANELS: &str = "No panel plug-ins installed";

/// Most items one panel draws, rows' and groups' included.
const MAX_ITEMS: usize = 500;

/// How deep rows and groups nest.
const MAX_DEPTH: usize = 6;

/// A `swatch` item's chip, in points.
const SWATCH: f32 = 16.0;

/// Most pixels on either side of an `image` item.
pub(super) const MAX_IMAGE_SIDE: u32 = 4096;
/// Most `image` items one panel draws: the rest show their `alt`.
pub(super) const MAX_IMAGES: usize = 16;
/// Most decoded pictures kept, across panels, the least recently drawn dropped first.
const KEPT_IMAGES: usize = 32;

/// The shortest time between two selection events to one panel, in seconds.
const SELECTION_INTERVAL: f64 = 0.25;

/// What a plug-in's panel shows.
#[derive(Clone, Debug, Default)]
pub struct PluginPanel {
    /// The `panel` the plug-in answered last (`null` until it answered).
    pub panel: Value,
    /// The fields' values, by field id: as the plug-in last gave them, then as they were set.
    pub values: Map<String, Value>,
    /// Whether each group is open, by its id (its label when it has none), once it was folded or
    /// unfolded; a group not in it is as its item's `open` says.
    pub groups: BTreeMap<String, bool>,
    /// Why the last event failed.
    pub error: Option<String>,
    /// The selection the plug-in was given with its last event ([`selection_key`]).
    pub seen: Option<u64>,
    /// When it was last sent a selection event (egui's input time, in seconds).
    pub selection_at: Option<f64>,
    /// The installation of the plug-in that answered ([`Plugin::serial`]).
    pub serial: u64,
    /// Whether its `open` event failed while a plug-in run held the documents: it is sent again
    /// once the run ends ([`show`]).
    pub retry_open: bool,
    /// The number of the answer it draws (`plugin.panelAnswer`'s `seq`): a later one, to an event
    /// sent from elsewhere, is drawn instead ([`adopt`]).
    pub answered: u64,
}

/// The id of plug-in `plugin`'s panel (`plugin:org.example.shapes`).
pub fn panel_id(plugin: &str) -> String {
    format!("{PREFIX}{plugin}")
}

/// The plug-in id of plug-in panel `panel`.
pub(crate) fn parse(panel: &str) -> Option<&str> {
    let id = panel.strip_prefix(PREFIX)?;
    let valid = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    valid.then_some(id)
}

/// The installed panel plug-in `id`.
fn installed(id: &str) -> Option<Arc<Plugin>> {
    registry::get(id).filter(|p| p.manifest().kind == Kind::Panel)
}

/// The plug-in's name as a menu or tab shows it: in the UI language from its translations.
fn name(p: &Plugin) -> String {
    p.manifest().shown_name(crate::i18n::current().code()).trim_end_matches('…').to_string()
}

/// Plug-in panel `panel`'s tab label: its plug-in's name, else its id once the plug-in is gone.
pub(crate) fn tab_label(panel: &str) -> Option<String> {
    let id = parse(panel)?;
    Some(installed(id).map_or_else(|| id.to_string(), |p| name(&p)))
}

/// Window › Plug-ins: the installed panel plug-ins, each an item that shows or hides its panel as
/// the Window menu's other panel items do, or a disabled row while none is installed.
pub fn window_menu() -> Vec<Node> {
    let items: Vec<Node> = registry::list()
        .iter()
        .filter(|p| p.manifest().kind == Kind::Panel)
        .map(|p| named(name(p), "window.panel", json!({ "panel": panel_id(p.id()), "toggle": true })))
        .collect();
    if items.is_empty() { vec![placeholder(NO_PANELS)] } else { items }
}

/// The open plug-in panels.
fn open_panels(ui: &UiState) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for p in crate::panel_docking::layout_of(ui).panels() {
        if p.starts_with(PREFIX) && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// `window.pluginPanel {id}`: show panel plug-in `id`'s panel as `window.panel` does (floating the
/// first time, else where it was, with its group when they were hidden together; refused in
/// Presentation Mode), and leave it be when it shows. → `{open: id, panel}`
pub(crate) fn open_command(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let id = p.get("id").and_then(Value::as_str).ok_or("missing `id`: a panel plug-in (see plugin.list)")?;
    check_panel_plugin(id)?;
    if app.ui.screen_mode >= 3 {
        return Err("panels can't be shown in Presentation Mode".into());
    }
    let panel = panel_id(id);
    crate::panel_docking::reveal_panel(app, &panel)?;
    Ok(json!({ "open": id, "panel": panel }))
}

/// Why plug-in `id` has no panel to show: it isn't installed, or it is no panel plug-in.
pub(crate) fn check_panel_plugin(id: &str) -> Result<(), String> {
    let plugin = registry::get(id).ok_or_else(|| format!("no plug-in `{id}` (see plugin.list)"))?;
    if plugin.manifest().kind != Kind::Panel {
        return Err(format!("`{id}` is a {}, not a panel", plugin.manifest().kind.name()));
    }
    Ok(())
}

/// Float plug-in panel `panel`.
pub(crate) fn float(app: &mut VectorcraftApp, panel: &str) -> Result<Value, String> {
    app.run("window.panel.float", json!({ "panel": panel }))
}

/// Per frame, before the panels are drawn: close the panels of plug-ins that are gone, and forget
/// what each panel that isn't open (closed, or hidden with its group) showed, so that opened again,
/// however it is, it asks its plug-in afresh. A panel behind another tab is open and remembers. A
/// panel whose plug-in was installed again since it answered forgets too, and asks the new one.
/// While plug-ins still load in the background (at launch), a panel whose plug-in isn't installed
/// yet stays open: the workspace restores it before its plug-in loads.
pub fn tidy(app: &mut VectorcraftApp) {
    let loading = app.session.plugins_loading();
    tidy_with(app, loading);
}

/// [`tidy`], with `loading` whether plug-ins still load in the background.
pub(super) fn tidy_with(app: &mut VectorcraftApp, loading: bool) {
    for panel in open_panels(&app.ui) {
        let gone = parse(&panel).is_none_or(|id| !loading && installed(id).is_none());
        if gone && let Err(e) = app.run("window.panel.close", json!({ "panel": panel })) {
            app.status(e);
        }
    }
    let open = open_panels(&app.ui);
    app.ui.plugin_panels.retain(|id, view| open.contains(&panel_id(id)) && installed(id).is_some_and(|p| p.serial() == view.serial));
}

/// Sends `event` to panel plug-in `id` with its fields' values, and keeps the answer, or why it
/// failed. The plug-in was given the selection as it was before the commands it answered with ran,
/// which it is then sent a selection event for, when it asks for them and they changed it.
fn send(app: &mut VectorcraftApp, id: &str, event: Value) {
    let values = app.ui.plugin_panels.get(id).map_or_else(|| json!({}), |p| Value::Object(p.values.clone()));
    let seen = selection_key(app);
    let serial = installed(id).map_or(0, |p| p.serial());
    let r = app.run("plugin.panelEvent", json!({ "id": id, "event": event, "values": values }));
    let view = app.ui.plugin_panels.entry(id.to_string()).or_default();
    // Also when it failed: the same selection isn't sent again and again.
    view.seen = Some(seen);
    view.serial = serial;
    match r {
        Ok(v) => {
            view.answered = v.get("seq").and_then(Value::as_u64).unwrap_or(view.answered);
            view.panel = v.get("panel").cloned().unwrap_or(Value::Null);
            let before = std::mem::take(&mut view.values);
            let mut budget = MAX_ITEMS;
            given_values(&view.panel, &before, &mut view.values, 0, &mut budget);
            view.error = None;
        }
        Err(e) => view.error = Some(e),
    }
}

/// Sends the events of one pass of panel plug-in `id` (a field's edit committed as a button is
/// clicked) in the order they happened, each with the values as the answer before it left them
/// ([`send`]). One that fails stops the rest: the panel then says why.
pub(super) fn send_all(app: &mut VectorcraftApp, id: &str, events: Vec<Value>) {
    for event in events {
        send(app, id, event);
        if app.ui.plugin_panels.get(id).is_none_or(|v| v.error.is_some()) {
            break;
        }
    }
}

/// What a selection event tells apart: the active document and the objects selected in it, in
/// order (not their anchors, nor edits to them).
fn selection_key(app: &VectorcraftApp) -> u64 {
    let mut h = DefaultHasher::new();
    match app.session.active() {
        Some(d) => (d.uid, &d.selection.objects).hash(&mut h),
        None => 0u8.hash(&mut h),
    }
    h.finish()
}

/// Panel plug-in `id`, which asks for selection events, while its panel shows: sent one when the
/// selection changed since its last event ([`selection_key`]). Not while a drag or typing goes on
/// (once it ends), and at most every [`SELECTION_INTERVAL`] seconds: a change within that is sent
/// once it has passed, a frame being asked for then.
fn selection_event(app: &mut VectorcraftApp, ctx: &egui::Context, id: &str) {
    // Typing in a field, the panel's own included: its answer could replace the field before the
    // edit commits.
    if app.session.in_interaction() || ctx.text_edit_focused() {
        return;
    }
    let Some(view) = app.ui.plugin_panels.get(id) else { return };
    if view.seen == Some(selection_key(app)) {
        return;
    }
    let now = ctx.input(|i| i.time);
    if let Some(wait) = view.selection_at.map(|at| at + SELECTION_INTERVAL - now).filter(|w| *w > 0.0) {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        return;
    }
    if let Some(v) = app.ui.plugin_panels.get_mut(id) {
        v.selection_at = Some(now);
    }
    send(app, id, json!({ "type": "selection" }));
    // The panel was drawn before the answer came: drawn again, it shows it.
    ctx.request_repaint();
}

/// Takes into `values` the values of the fields of `panel` (an answer, or a row or group in it,
/// folded or not): the value the answer gives a field, else the one it had in `before`, else the
/// value the field shows without one ([`shown_default`]). A value the field can't show ([`shows`]:
/// another type, a choice it doesn't offer, any value for an `int` whose bounds hold no whole
/// number) is passed over. A `number` or `int` value, given or kept, is brought within the field's
/// current bounds ([`number_bounds`]), and an `int`'s is rounded to a whole number first and kept as
/// one. A field the answer no longer has keeps no value. Only the fields the panel draws have
/// values: those of the five field types, in rows and groups (folded or not), and none inside an
/// item of a type it doesn't draw, nor past the [`MAX_ITEMS`] the panel takes (`budget`, counted as
/// [`Fields::items`] counts them).
fn given_values(panel: &Value, before: &Map<String, Value>, values: &mut Map<String, Value>, depth: usize, budget: &mut usize) {
    let Some(items) = panel.get("items").and_then(Value::as_array) else { return };
    for item in items {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let shown = |v: &&Value| shows(item, v);
        let field = matches!(item.get("type").and_then(Value::as_str), Some("bool" | "string" | "number" | "int" | "choice"));
        if field
            && let Some(id) = item.get("id").and_then(Value::as_str).filter(|id| !id.is_empty())
            && let Some(v) = item.get("value").filter(shown).or_else(|| before.get(id).filter(shown)).cloned().or_else(|| shown_default(item))
        {
            let v = match (item.get("type").and_then(Value::as_str), v.as_f64()) {
                (Some(kind @ ("number" | "int")), Some(n)) => {
                    let NumberBounds { min, max, .. } = number_bounds(item);
                    let int = kind == "int";
                    let fitted = (if int { n.round() } else { n }).clamp(min, max);
                    if fitted == n && (!int || v.is_i64()) {
                        v
                    } else if int {
                        json!(fitted as i64)
                    } else {
                        json!(fitted)
                    }
                }
                _ => v,
            };
            values.insert(id.to_string(), v);
        }
        if depth < MAX_DEPTH && matches!(item.get("type").and_then(Value::as_str), Some("row" | "group")) {
            given_values(item, before, values, depth + 1, budget);
        }
    }
}

/// Counts against `budget` the items of `items` and of the rows and groups in them, as
/// [`Fields::items`] would draw them: for a folded group, whose items the panel takes but doesn't
/// draw.
fn skip_items(items: &[Value], depth: usize, budget: &mut usize) {
    for item in items {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        if depth < MAX_DEPTH
            && matches!(item.get("type").and_then(Value::as_str), Some("row" | "group"))
            && let Some(inner) = item.get("items").and_then(Value::as_array)
        {
            skip_items(inner, depth + 1, budget);
        }
    }
}

/// Whether field `item` can show value `v`: a boolean for a `bool`, text for a `string`, a finite
/// number for a `number` or an `int` whose bounds hold a whole number, and one of its options for a
/// `choice`. Numeric values are accepted before rounding and clamping by [`given_values`]. No value
/// for an item of another type.
fn shows(item: &Value, v: &Value) -> bool {
    match item.get("type").and_then(Value::as_str) {
        Some("bool") => v.is_boolean(),
        Some("string") => v.is_string(),
        Some("number") => v.as_f64().is_some_and(f64::is_finite),
        Some("int") => number_bounds(item).fits && v.as_f64().is_some_and(f64::is_finite),
        Some("choice") => item.get("options").and_then(Value::as_array).is_some_and(|o| v.is_string() && o.contains(v)),
        _ => false,
    }
}

/// The value field `item` shows while it has none: unchecked for a `bool`, empty for a `string`,
/// and 0 for a `number` or `int`, brought within its bounds ([`number_bounds`]). None for an `int`
/// whose bounds hold no whole number, for a `choice` (which shows none picked), and for any other
/// item.
fn shown_default(item: &Value) -> Option<Value> {
    if item.get("id").and_then(Value::as_str).is_none_or(str::is_empty) {
        return None;
    }
    match item.get("type").and_then(Value::as_str)? {
        "bool" => Some(json!(false)),
        "string" => Some(json!("")),
        "number" => {
            let b = number_bounds(item);
            Some(json!(0.0_f64.clamp(b.min, b.max)))
        }
        "int" => {
            let b = number_bounds(item);
            b.fits.then(|| json!(0.0_f64.clamp(b.min, b.max) as i64))
        }
        _ => None,
    }
}

/// The range a `number` or `int` field takes ([`number_bounds`]).
struct NumberBounds {
    min: f64,
    /// At least `min`.
    max: f64,
    /// Whether the field takes any value: false for an `int` whose bounds hold no whole number.
    fits: bool,
}

/// The bounds of `number` or `int` field `item`: its `min` and `max`, ±1e9 when one is missing.
/// An `int` takes the whole numbers within them that an `i64` holds exactly.
fn number_bounds(item: &Value) -> NumberBounds {
    /// The largest whole number an `f64` holds exactly that is no larger than `i64::MAX`.
    const LARGEST: f64 = (i64::MAX - 1023) as f64;
    let num = |k: &str| item.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
    let (min, max) = (num("min").unwrap_or(-1e9), num("max").unwrap_or(1e9));
    let int = item.get("type").and_then(Value::as_str) == Some("int");
    let (min, max) = if int { (min.ceil().max(i64::MIN as f64), max.floor().min(LARGEST)) } else { (min, max.max(min)) };
    NumberBounds { min, max: max.max(min), fits: min <= max }
}

/// Panel plug-in `id`'s panel, when automation or a script sent its plug-in an event since the
/// answer it draws: it draws that answer from then on, its fields taking their values as from an
/// answer of its own ([`given_values`]).
fn adopt(app: &mut VectorcraftApp, id: &str) {
    let Some((seq, panel)) = app.session.panel_answer(id).map(|(n, p)| (n, p.clone())) else { return };
    let Some(view) = app.ui.plugin_panels.get_mut(id).filter(|v| seq > v.answered) else { return };
    view.answered = seq;
    view.panel = panel;
    let before = std::mem::take(&mut view.values);
    let mut budget = MAX_ITEMS;
    given_values(&view.panel, &before, &mut view.values, 0, &mut budget);
    view.error = None;
}

/// Plug-in panel `panel`'s contents (the dock or its floating group draws its tab).
pub(crate) fn show(app: &mut VectorcraftApp, ui: &mut Ui, panel: &str) {
    let Some(id) = parse(panel).map(str::to_string) else { return };
    let Some(plugin) = installed(&id) else {
        Text::new(tl!("This plug-in is no longer installed.")).shade(Shade::Muted).show(ui);
        return;
    };
    // Asked what it shows when drawn for the first time since it opened, and again once a run that
    // held the documents when it was asked has ended.
    let busy = app.session.plugin_calls_open();
    let ask = app.ui.plugin_panels.get(&id).is_none_or(|v| v.retry_open && !busy);
    if ask {
        send(app, &id, json!({ "type": "open" }));
        if let Some(v) = app.ui.plugin_panels.get_mut(&id) {
            v.retry_open = busy && v.error.is_some();
        }
    }
    adopt(app, &id);
    let Some(view) = app.ui.plugin_panels.get(&id).cloned() else { return };
    let (mut values, mut groups) = (view.values, view.groups);
    let mut events = Vec::new();
    let mut pick = None;
    let mut budget = MAX_ITEMS;
    let can_pick = file_asks::can(app, PickKind::Open);
    // Items taller than the panel scroll, the error under them included.
    Stack::new().id_salt((panel, "scroll")).fill().scroll(Scroll::vertical()).show(ui, |ui, _| {
        if let Some(items) = view.panel.get("items").and_then(Value::as_array) {
            let mut f = Fields {
                panel: &id,
                serial: plugin.serial(),
                values: &mut values,
                groups: &mut groups,
                events: &mut events,
                pick: &mut pick,
                can_pick,
                budget: &mut budget,
                images: 0,
            };
            f.items(ui, items, 0);
        }
        if let Some(e) = &view.error {
            Notice::new(Tone::Bad, e.clone()).show(ui);
        }
    });
    if let Some(v) = app.ui.plugin_panels.get_mut(&id) {
        (v.values, v.groups) = (values, groups);
    }
    // The answers came after the panel was drawn: drawn again, it shows them.
    if !events.is_empty() {
        ui.ctx().request_repaint();
    }
    send_all(app, &id, events);
    if let Some((target, extensions)) = pick {
        pick_file(app, &id, target, extensions);
    }
    if plugin.manifest().panel_events.contains(&PanelEvent::Selection) {
        selection_event(app, ui.ctx(), &id);
    }
}

/// File field `target` of panel plug-in `id` clicked: an open dialog for files with `extensions`
/// (any file without them), and the file picked sent as a `file` event with its name and bytes,
/// never its folder. A file that can't be read, or is larger than a panel takes, sends nothing and
/// is said under the panel. A file picked after the plug-in was installed again sends nothing.
fn pick_file(app: &mut VectorcraftApp, id: &str, target: String, extensions: Vec<String>) {
    let id = id.to_string();
    let exts: Vec<&str> = extensions.iter().map(String::as_str).collect();
    let mut request = PickRequest::open("plugin-panel");
    if !exts.is_empty() {
        request = request.filter(exts.join(", ").to_uppercase(), &exts);
    }
    let owner = if app.session.active().is_some() { Owner::Document } else { Owner::Free };
    // A file picked for this installation of the plug-in never goes to one installed in its place
    // while the dialog was open.
    let serial = installed(&id).map(|p| p.serial());
    let asker = id.clone();
    let current = move |_: &VectorcraftApp| installed(&asker).map(|p| p.serial()) == serial;
    file_asks::ask_while(app, request, owner, current, move |app, picked| {
        match read_picked(app, picked)? {
            Ok((name, bytes)) => {
                let event = json!({ "type": "file", "target": target, "name": name, "dataBase64": vectorcraft_format::base64_encode(&bytes) });
                send(app, &id, event);
            }
            Err(e) => app.ui.plugin_panels.entry(id).or_default().error = Some(e),
        }
        Ok(Value::Null)
    });
}

// The message below names the size.
const _: () = assert!(MAX_FILE == 4 << 20);

/// The name, without its folder, and the bytes of the file `picked` for a panel: as the browser
/// read it, or read from its path, at most [`MAX_FILE`] bytes. `Err` when the pick was cancelled;
/// `Ok(Err)` says why a file can't be sent.
fn read_picked(app: &VectorcraftApp, picked: Picked) -> Result<Result<(String, Vec<u8>), String>, String> {
    let (name, bytes) = match picked {
        Picked::Failed(error) => return Ok(Err(error)),
        Picked::Cancelled => return Err("cancelled".to_string()),
        Picked::Contents(files) => files.into_iter().next().ok_or("cancelled")?,
        picked => {
            let path = picked.first_path().ok_or("cancelled")?;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let path = path.to_string_lossy();
            let read = match (&app.services.read_head, &app.services.read) {
                (Some(read), _) => read(&path, MAX_FILE + 1),
                (None, Some(read)) => read(&path),
                _ => Err("no file reader".to_string()),
            };
            match read {
                Ok(bytes) => (name, bytes),
                Err(e) => return Ok(Err(e)),
            }
        }
    };
    let name = std::path::Path::new(&name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if bytes.len() > MAX_FILE {
        return Ok(Err(tl!("The file is larger than 4 MiB, the most a plug-in panel is given.").to_string()));
    }
    Ok(Ok((name, bytes)))
}

/// The texture of an `image` item's `dataBase64`: a PNG or JPEG of at most [`MAX_FILE`] bytes and
/// [`MAX_IMAGE_SIDE`] pixels a side, decoded once and kept among the last [`KEPT_IMAGES`] drawn (keyed by its data).
pub(super) fn picture(ctx: &egui::Context, data: &str) -> Result<egui::TextureHandle, String> {
    let mut h = DefaultHasher::new();
    data.hash(&mut h);
    let key = h.finish();
    let slot = egui::Id::unique("plugin-panel-images");
    let kept = ctx.data_mut(|d| {
        let list = d.get_temp_mut_or_default::<Vec<(u64, egui::TextureHandle)>>(slot);
        let i = list.iter().position(|(k, _)| *k == key)?;
        let hit = list.remove(i);
        list.insert(0, hit.clone());
        Some(hit.1)
    });
    if let Some(tex) = kept {
        return Ok(tex);
    }
    if data.is_empty() {
        return Err("The image has no data.".into());
    }
    if vectorcraft_format::base64_decoded_len(data) > MAX_FILE as u64 {
        return Err("The image is larger than 4 MiB.".into());
    }
    let bytes = vectorcraft_format::base64_decode(data).ok_or("The image's data isn't base64.")?;
    let format = image::guess_format(&bytes).ok().filter(|f| matches!(f, image::ImageFormat::Png | image::ImageFormat::Jpeg));
    let format = format.ok_or("The image isn't a PNG or a JPEG.")?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(MAX_IMAGE_SIDE), Some(MAX_IMAGE_SIDE));
    limits.max_alloc = Some(u64::from(MAX_IMAGE_SIDE) * u64::from(MAX_IMAGE_SIDE) * 4);
    reader.limits(limits);
    let rgba = reader.decode().map_err(|e| format!("The image can't be read: {e}"))?.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let tex = ctx.load_texture("plugin-panel-image", egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()), egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| {
        let list = d.get_temp_mut_or_default::<Vec<(u64, egui::TextureHandle)>>(slot);
        list.insert(0, (key, tex.clone()));
        list.truncate(KEPT_IMAGES);
    });
    Ok(tex)
}

/// A `swatch` item's `color`: `#rrggbb`, else none (a chip crossed out).
fn color(hex: &str) -> Option<egui::Color32> {
    let hex = hex.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(egui::Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?))
}

/// The file extensions a file field's `extensions` list: lower-case letters and digits, 1-16 of
/// them each, at most 16 extensions; others are left out.
fn extensions(it: &Value) -> Vec<String> {
    let valid = |e: &&str| (1..=16).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let list = it.get("extensions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    list.iter().filter_map(Value::as_str).filter(valid).take(16).map(str::to_string).collect()
}

/// What drawing a panel's items collects: the values set, the groups folded, and the events to
/// send, in order.
struct Fields<'a> {
    panel: &'a str,
    /// The installation of the plug-in drawn ([`Plugin::serial`]).
    serial: u64,
    values: &'a mut Map<String, Value>,
    groups: &'a mut BTreeMap<String, bool>,
    events: &'a mut Vec<Value>,
    /// The file field clicked: its id and the extensions it takes.
    pick: &'a mut Option<(String, Vec<String>)>,
    /// Whether file fields can show an open dialog here.
    can_pick: bool,
    /// How many more items may be drawn.
    budget: &'a mut usize,
    /// How many `image` items were drawn.
    images: usize,
}

impl Fields<'_> {
    fn items(&mut self, ui: &mut Ui, items: &[Value], depth: usize) {
        for it in items {
            if *self.budget == 0 {
                return;
            }
            *self.budget -= 1;
            self.item(ui, it, depth);
        }
    }

    /// One item: `text`, `heading`, `separator`, `button`, `file` (a button that opens a file
    /// dialog for its `extensions`; off where the app can show none), `string` (a text field,
    /// `multiline` for several lines), `number` and `int` (`min`, `max`, `step`, `unit`), `bool` (a
    /// checkbox), `choice` (a dropdown of `options`), `row` (its `items` side by side) or `group`
    /// (its `items` under a `label` that folds, `open` at first unless it says `false`), `image` (a
    /// PNG or JPEG, [`Fields::image`]) or `swatch` (a colour chip, `#rrggbb` `color`, and its
    /// `label`; with an `id` a click is an event). A control
    /// is named by its `label`, else by its `id`.
    fn item(&mut self, ui: &mut Ui, it: &Value, depth: usize) {
        let s = |k: &str| it.get(k).and_then(Value::as_str).unwrap_or_default();
        let id = s("id");
        let label = if s("label").is_empty() { id.to_string() } else { s("label").to_string() };
        // The installation is part of a control's identity, so a draft typed for one is never sent
        // to a plug-in installed in its place.
        let key = (self.panel.to_string(), self.serial, id.to_string());
        let enabled = it.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        match s("type") {
            "text" => {
                Text::new(s("text").to_string()).show(ui);
            }
            "heading" => {
                Text::new(s("text").to_string()).role(TypeRole::BodyStrong).show(ui);
            }
            "separator" => {
                Divider::horizontal().show(ui);
            }
            "button" if !id.is_empty() => {
                if Button::new(label).id_salt(key).enabled(enabled).show(ui).clicked() {
                    self.events.push(json!({ "type": "click", "target": id }));
                }
            }
            "file" if !id.is_empty() => {
                if Button::new(label).id_salt(key).enabled(enabled && self.can_pick).show(ui).clicked() {
                    *self.pick = Some((id.to_string(), extensions(it)));
                }
            }
            "string" if !id.is_empty() => {
                let lines = if it.get("multiline").and_then(Value::as_bool).unwrap_or(false) { 4 } else { 1 };
                let now = self.values.get(id).and_then(Value::as_str).unwrap_or_default().to_string();
                let mut typed = None;
                Field::new(label.clone()).id_salt(key.clone()).show(ui, |ui, _| {
                    typed = TextField::new(label.clone(), Bind::given(now.clone()))
                        .lines(lines)
                        .id_salt(key.clone())
                        .show(ui)
                        .events
                        .committed()
                        .cloned();
                });
                if let Some(text) = typed.filter(|t| *t != now) {
                    self.set(id, json!(text));
                }
            }
            kind @ ("number" | "int") if !id.is_empty() => {
                let int = kind == "int";
                let num = |k: &str| it.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
                let NumberBounds { min, max, fits } = number_bounds(it);
                let now = self.values.get(id).and_then(Value::as_f64).unwrap_or(0.0);
                let (step, unit) = (num("step").filter(|s| *s > 0.0), s("unit"));
                let mut typed = None;
                Field::new(label.clone()).id_salt(key.clone()).show(ui, |ui, _| {
                    let mut field = NumberField::new(label.clone(), Bind::given(Some(now))).range(min..=max).id_salt(key.clone());
                    if let Some(step) = step {
                        field = field.step(step);
                    }
                    if !unit.is_empty() {
                        field = field.unit(unit.to_string());
                    }
                    if int {
                        field = field.commit_decimals(0);
                    }
                    typed = field.show(ui).edit.events.committed().copied().flatten();
                });
                let typed = typed.filter(|_| fits).map(|v| (if int { v.round() } else { v }).clamp(min, max));
                if let Some(v) = typed.filter(|v| *v != now) {
                    self.set(id, if int { json!(v as i64) } else { json!(v) });
                }
            }
            "bool" if !id.is_empty() => {
                let on = self.values.get(id).and_then(Value::as_bool).unwrap_or(false);
                if let Some(now) = Checkbox::new(Bind::given(on)).label(label).id_salt(key).show(ui).value().copied().filter(|now| *now != on) {
                    self.set(id, json!(now));
                }
            }
            "choice" if !id.is_empty() => {
                let options: Vec<&str> =
                    it.get("options").and_then(Value::as_array).map(|o| o.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                let entries: Vec<Entry<usize>> = options.iter().enumerate().map(|(i, o)| Entry::new(i, o.to_string())).collect();
                let now = self.values.get(id).and_then(Value::as_str).and_then(|v| options.iter().position(|o| *o == v));
                let mut picked = None;
                Field::new(label.clone()).id_salt(key.clone()).show(ui, |ui, _| {
                    let value = now.map_or(Mixed::Mixed, Mixed::Same);
                    picked = Select::new(label.clone(), Bind::given(value), &entries).id_salt(key.clone()).show(ui).events.committed().copied();
                });
                if let Some(o) = picked.filter(|i| Some(*i) != now).and_then(|i| options.get(i)) {
                    self.set(id, json!(o));
                }
            }
            "image" => self.image(ui, it, id),
            "swatch" => {
                let color = color(s("color"));
                let mut clicked = false;
                Row::new().show(ui, |ui, _| {
                    let sense = if id.is_empty() { egui::Sense::hover() } else { egui::Sense::click() };
                    let (rect, response) = ui.allocate_exact_size(egui::vec2(SWATCH, SWATCH), sense);
                    let painter = ui.painter();
                    match color {
                        Some(c) => _ = painter.rect_filled(rect, 2.0, c),
                        None => _ = painter.line_segment([rect.left_bottom(), rect.right_top()], egui::Stroke::new(1.5, super::swatches::OFF_MARK)),
                    }
                    painter.rect_stroke(
                        rect,
                        2.0,
                        egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
                        egui::StrokeKind::Inside,
                    );
                    let enabled = ui.is_enabled();
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label.clone()));
                    clicked = response.clicked();
                    Text::new(label.clone()).show(ui);
                });
                if clicked && enabled {
                    self.events.push(json!({ "type": "click", "target": id }));
                }
            }
            "row" if depth < MAX_DEPTH => {
                let items = it.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                Row::new().wrap(true).show(ui, |ui, _| self.items(ui, &items, depth + 1));
            }
            "group" if depth < MAX_DEPTH => {
                let items = it.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                let group = if id.is_empty() { label.clone() } else { id.to_string() };
                let mut open = self.groups.get(&group).copied().unwrap_or_else(|| it.get("open").and_then(Value::as_bool).unwrap_or(true));
                let mut drawn = false;
                Section::new(label).id_salt((self.panel.to_string(), "group", group.clone())).open(Bind::bound(&mut open)).show(ui, |ui, _| {
                    drawn = true;
                    self.items(ui, &items, depth + 1);
                });
                // Folded, its items still count, so the items after it are the ones the panel
                // takes values from ([`given_values`]).
                if !drawn {
                    skip_items(&items, depth + 1, self.budget);
                }
                self.groups.insert(group, open);
            }
            _ => {}
        }
    }

    /// An `image` item: the PNG or JPEG of its `dataBase64`, at its `width` in points (else its
    /// own), no wider than the panel, its height in proportion. With an `id` a click on it is an
    /// event: `{"type": "click", "target": id, "x", "y"}` in the image's own pixels. Data it can't
    /// draw shows its `alt` and why.
    fn image(&mut self, ui: &mut Ui, it: &Value, id: &str) {
        let alt = it.get("alt").and_then(Value::as_str).unwrap_or_default().to_string();
        let data = it.get("dataBase64").and_then(Value::as_str).unwrap_or_default();
        self.images += 1;
        let tex = if self.images > MAX_IMAGES { Err(format!("A panel shows at most {MAX_IMAGES} images.")) } else { picture(ui.ctx(), data) };
        let tex = match tex {
            Ok(tex) => tex,
            Err(e) => {
                Text::new(alt).shade(Shade::Muted).show(ui);
                Notice::new(Tone::Bad, e).show(ui);
                return;
            }
        };
        let [w, h] = tex.size().map(|v| v as f32);
        let want = it.get("width").and_then(Value::as_f64).filter(|v| v.is_finite() && *v > 0.0).map_or(w, |v| v as f32);
        let shown = want.min(ui.available_width()).max(1.0);
        let sense = if id.is_empty() { egui::Sense::hover() } else { egui::Sense::click() };
        let (rect, response) = ui.allocate_exact_size(egui::vec2(shown, shown * h / w), sense);
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
        let enabled = ui.is_enabled();
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, enabled, alt.clone()));
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let at = |v: f32, from: f32, len: f32, px: f32| ((v - from) / len * px).floor().clamp(0.0, px - 1.0) as u32;
            let (x, y) = (at(p.x, rect.min.x, rect.width(), w), at(p.y, rect.min.y, rect.height(), h));
            self.events.push(json!({ "type": "click", "target": id, "x": x, "y": y }));
        }
    }

    /// Field `id` was set to `value`: an event to send.
    fn set(&mut self, id: &str, value: Value) {
        self.values.insert(id.to_string(), value.clone());
        self.events.push(json!({ "type": "change", "target": id, "value": value }));
    }
}
