//! Plug-ins bundled with the page: `bundled-plugins.json` beside it lists `.wasm` modules of the
//! same origin as `[{"file", "sha256"}]`. Each is fetched before the app starts and installed with
//! the permissions and budget it asks for, as if a person had approved it, since whoever serves the
//! page serves the app itself. A module whose SHA-256 isn't the one listed is left out. Without the
//! list, nothing is installed. The web build keeps no plug-in store, so this runs at each load.

use serde_json::{Value, json};
use vectorcraft_engine::cmd::plugin::InstallApproval;
use vectorcraft_ui_egui::VectorcraftApp;

const LIST: &str = "bundled-plugins.json";

/// The listed modules, as (SHA-256, bytes).
pub(crate) async fn fetch() -> Vec<(String, Vec<u8>)> {
    let Ok(list) = crate::fonts::fetch(LIST, "", 10_000).await else { return vec![] };
    let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(&list) else {
        log::error!("vectorcraft-web: {LIST} isn't a list");
        return vec![];
    };
    let mut out = vec![];
    for e in entries {
        let (Some(file), Some(sha)) = (e["file"].as_str(), e["sha256"].as_str()) else { continue };
        // Same origin only: a bare file name.
        if file.contains(['/', ':', '\\']) {
            continue;
        }
        match crate::fonts::fetch(file, "", 30_000).await {
            Ok(bytes) => out.push((sha.to_ascii_lowercase(), bytes)),
            Err(e) => log::error!("vectorcraft-web: bundled plug-in {file}: {e}"),
        }
    }
    out
}

/// Installs `modules` in `app`'s session ([`install_one`]).
pub(crate) fn install(app: &mut VectorcraftApp, modules: Vec<(String, Vec<u8>)>) {
    for (sha, bytes) in modules {
        if let Err(e) = install_one(app, &sha, &bytes) {
            log::error!("vectorcraft-web: bundled plug-in {sha}: {e}");
        }
    }
}

/// Installs module `bytes` when its SHA-256 is `sha`, granted what it asks for.
pub fn install_one(app: &mut VectorcraftApp, sha: &str, bytes: &[u8]) -> Result<Value, String> {
    let data = vectorcraft_format::base64_encode(bytes);
    let info = app.session.execute("plugin.inspect", &json!({"dataBase64": data})).map_err(|e| e.to_string())?;
    let hash = info["hash"].as_str().unwrap_or_default();
    if hash != sha {
        return Err(format!("its SHA-256 is {hash}, not the one listed"));
    }
    let permissions: Vec<String> = info["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let heavy = info["budget"].as_str() == Some("heavy");
    app.session.approve_plugin_install(InstallApproval {
        id: info["id"].as_str().unwrap_or_default().to_string(),
        hash: hash.to_string(),
        permissions: permissions.clone(),
        heavy,
    });
    let mut install = json!({"dataBase64": data, "hash": hash, "replace": true});
    if !permissions.is_empty() {
        install["grant"] = json!(permissions);
    }
    if heavy {
        install["allowHeavy"] = json!(true);
    }
    let r = app.session.execute("plugin.install", &install).map_err(|e| e.to_string());
    app.session.clear_plugin_install_approval();
    r
}
