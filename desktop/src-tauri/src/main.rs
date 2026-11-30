// thync on the desktop: a cloud that wanders the screen and shows what thync sees (ui/pet.js), a menu bar icon,
// and the usual thync page in its own window. The hub keeps running on its own, so the web page stays available.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt;

const HUB: &str = "http://127.0.0.1:8765";

fn state_dir() -> PathBuf {
    std::env::var("THYNC_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".thync"))
}

/// Optional ~/.thync/pet.json, for a thync that sits behind another server: "hub" (base URL), "token_file",
/// "token_header", "open" (page URL, {token} filled in) and "sprites" (a folder of character frames).
fn cfg_value(key: &str) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(state_dir().join("pet.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()?.get(key).cloned()
}

fn cfg(key: &str) -> Option<String> {
    cfg_value(key)?.as_str().map(String::from)
}

/// pet.json "wander": false keeps the character where it was put.
#[tauri::command]
fn wander() -> bool {
    cfg_value("wander") != Some(serde_json::Value::Bool(false))
}

/// Open one session in the Claude app by its Remote Control id (status.json "bridge").
#[tauri::command]
fn open_session(id: String) -> Result<(), String> {
    if id.is_empty() {
        // no session to name: just bring the Claude app forward
        return Command::new("/usr/bin/open").args(["-a", "Claude"]).spawn().map(|_| ()).map_err(|e| e.to_string());
    }
    let ok = (id.starts_with("session_") || id.starts_with("cse_"))
        && id.len() <= 80
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !ok {
        return Err("bad session id".into());
    }
    Command::new("/usr/bin/open").arg(format!("claude://code/{id}")).spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn token() -> Option<String> {
    std::fs::read_to_string(cfg("token_file").map(PathBuf::from).unwrap_or_else(|| state_dir().join("token")))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// The thync checkout this app was built from; used to start the hub when there is no ~/.thync/run.sh.
fn repo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// What the cloud shows: GET /status.json from the hub. Done here, not in the page, so the token stays out of it.
#[tauri::command]
fn status() -> Result<serde_json::Value, String> {
    let token = token().ok_or("thync 토큰이 없어요")?;
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(3)).build();
    agent
        .get(&format!("{}/status.json", cfg("hub").unwrap_or_else(|| HUB.to_string())))
        .set(&cfg("token_header").unwrap_or_else(|| "X-Thync-Token".to_string()), &token)
        .call()
        .map_err(|e| e.to_string())?
        .into_json::<serde_json::Value>()
        .map_err(|e| e.to_string())
}

fn show_main(app: &AppHandle) -> tauri::Result<()> {
    if let Some(w) = app.get_webview_window("main") {
        w.show()?;
        w.unminimize()?;
        return w.set_focus();
    }
    let tok = token().unwrap_or_default();
    let url: tauri::Url = match cfg("open") {
        Some(open) => open.replace("{token}", &tok),
        None => format!("{HUB}/#t={tok}"),
    }
    .parse()
    .map_err(|_| tauri::Error::InvalidWebviewUrl("pet.json open"))?;
    let w = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("thync")
        .inner_size(1400.0, 900.0)
        .build()?;
    w.set_focus()
}

/// Character frames to draw instead of the cloud, as PNG bytes by frame name; None keeps the cloud.
#[tauri::command]
fn sprites() -> Option<serde_json::Value> {
    let dir = PathBuf::from(cfg("sprites")?);
    let mut out = serde_json::Map::new();
    for name in ["idle", "swing-up", "hit", "hit-spark", "hit-burst"] {
        out.insert(name.to_string(), serde_json::json!(std::fs::read(dir.join(format!("{name}.png"))).ok()?));
    }
    Some(out.into())
}

#[tauri::command]
fn open_thync(app: AppHandle) -> Result<(), String> {
    show_main(&app).map_err(|e| e.to_string())
}

/// A macOS notification and a short sound, for a question waiting on me or a long run that just ended.
#[tauri::command]
fn notify(app: AppHandle, title: String, body: String, done: Option<bool>) {
    let _ = app.notification().builder().title(title).body(body).show();
    if done == Some(true) && cfg_value("done_sound") == Some(serde_json::Value::Bool(false)) {
        return; // pet.json "done_sound": false: a finished run notifies without the sound
    }
    let _ = Command::new("/usr/bin/afplay")
        .arg("/System/Library/Sounds/Glass.aiff")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Start the hub in the background, through a login shell so it finds the same python3 and gh as the terminal.
/// ~/.thync/run.sh wins when it exists (it may pick a GitHub account); the hub outlives this app either way.
#[tauri::command]
fn start_hub() -> Result<(), String> {
    if cfg("hub").is_some() {
        return Ok(()); // someone else runs that server
    }
    let run = state_dir().join("run.sh");
    let mut cmd = Command::new("/bin/zsh");
    if run.exists() {
        cmd.arg("-lc").arg("sh \"$0\"").arg(run);
    } else {
        let log = state_dir().join("server.log");
        cmd.arg("-lc")
            .arg("nohup python3 -u -m thync >> \"$0\" 2>&1 < /dev/null &")
            .arg(log)
            .current_dir(repo_dir());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![status, open_thync, notify, start_hub, sprites, wander, open_session])
        .setup(|app| {
            // Lives in the menu bar, not the Dock.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let open = MenuItem::with_id(app, "open", "thync 열기", true, None::<&str>)?;
            let toggle = MenuItem::with_id(app, "toggle", "구름 숨기기 / 보이기", true, None::<&str>)?;
            let hub = MenuItem::with_id(app, "hub", "허브 켜기", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "종료", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &toggle, &hub, &quit])?;
            let face = cfg("sprites").and_then(|d| std::fs::read(PathBuf::from(d).join("idle.png")).ok());
            let icon = match &face {
                Some(bytes) => Image::from_bytes(bytes)?,
                None => Image::from_bytes(include_bytes!("../icons/tray.png"))?,
            };
            TrayIconBuilder::with_id("tray")
                .icon(icon)
                .icon_as_template(face.is_none())
                .tooltip("thync")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => {
                        let _ = show_main(app);
                    }
                    "toggle" => {
                        if let Some(w) = app.get_webview_window("pet") {
                            let _ = if w.is_visible().unwrap_or(true) { w.hide() } else { w.show() };
                        }
                    }
                    "hub" => {
                        let _ = start_hub();
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("thync desktop failed to start");
    app.run(|_, event| {
        // Closing the thync window or hiding the cloud keeps the app in the menu bar; only 종료 quits.
        if let RunEvent::ExitRequested { code: None, api, .. } = event {
            api.prevent_exit();
        }
    });
}
