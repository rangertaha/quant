use tauri::{
  menu::{Menu, MenuBuilder, MenuItem, PredefinedMenuItem, SubmenuBuilder},
  tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
  Emitter, Manager,
};
use tauri_plugin_dialog::DialogExt;

// Builds the native File/View/Help menu bar. File's Export/Import/Check-updates
// items need React state (the open layout document, the update-check flow),
// so they emit a `menu://*` event the frontend subscribes to (see
// ui/src/lib/nativeMenu.ts) rather than trying to reach into the webview
// directly. Quit/Reload/Fullscreen need no frontend round-trip and are
// handled entirely here.
fn build_app_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
  let file_menu = SubmenuBuilder::new(app, "File")
    .text("export-layout", "Export Layout…")
    .text("import-layout", "Import Layout…")
    .separator()
    .item(&PredefinedMenuItem::quit(app, None)?)
    .build()?;
  let view_menu = SubmenuBuilder::new(app, "View")
    .text("toggle-fullscreen", "Toggle Fullscreen")
    .text("reload", "Reload")
    .build()?;
  let help_menu = SubmenuBuilder::new(app, "Help")
    .text("about", "About Quant Terminal")
    .text("check-updates", "Check for Updates…")
    .build()?;
  MenuBuilder::new(app)
    .items(&[&file_menu, &view_menu, &help_menu])
    .build()
}

fn on_app_menu_event(app: &tauri::AppHandle, id: &str) {
  let Some(window) = app.get_webview_window("main") else { return };
  match id {
    "export-layout" => {
      let _ = app.emit("menu://export-layout", ());
    }
    "import-layout" => {
      let _ = app.emit("menu://import-layout", ());
    }
    "check-updates" => {
      let _ = app.emit("menu://check-updates", ());
    }
    "toggle-fullscreen" => {
      if let Ok(fs) = window.is_fullscreen() {
        let _ = window.set_fullscreen(!fs);
      }
    }
    "reload" => {
      let _ = window.eval("location.reload()");
    }
    "about" => {
      app
        .dialog()
        .message(format!(
          "Quant Terminal v{}\nA desktop trading terminal for quant serve.",
          app.package_info().version
        ))
        .title("About Quant Terminal")
        .show(|_| {});
    }
    _ => {}
  }
}

// System tray: left-click shows/focuses the main window (a closed-to-tray
// minimize pattern); the context menu also offers Show/Hide/Quit directly, so
// the window never becomes unreachable if it was hidden rather than closed.
fn build_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
  // Degrade gracefully rather than panicking the whole app at startup: an
  // icon is configured in tauri.conf.json today, so this should always
  // resolve, but a future config/platform change that leaves it unresolved
  // must not crash launch over a tray icon.
  let Some(icon) = app.default_window_icon().cloned() else {
    log::error!("no default window icon resolved; skipping system tray");
    return Ok(());
  };
  let show_item = MenuItem::with_id(app, "tray-show", "Show", true, None::<&str>)?;
  let hide_item = MenuItem::with_id(app, "tray-hide", "Hide", true, None::<&str>)?;
  let quit_item = MenuItem::with_id(app, "tray-quit", "Quit", true, None::<&str>)?;
  let menu = Menu::with_items(app, &[&show_item, &hide_item, &quit_item])?;

  TrayIconBuilder::new()
    .icon(icon)
    .menu(&menu)
    .on_menu_event(|app, event| match event.id.as_ref() {
      "tray-quit" => app.exit(0),
      "tray-show" => {
        if let Some(w) = app.get_webview_window("main") {
          let _ = w.show();
          let _ = w.set_focus();
        }
      }
      "tray-hide" => {
        if let Some(w) = app.get_webview_window("main") {
          let _ = w.hide();
        }
      }
      _ => {}
    })
    .on_tray_icon_event(|tray, event| {
      if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
        let app = tray.app_handle();
        if let Some(w) = app.get_webview_window("main") {
          let _ = w.show();
          let _ = w.set_focus();
        }
      }
    })
    .build(app)?;
  Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  let mut builder = tauri::Builder::default();

  // Must be registered before any other plugin (see tauri-plugin-single-instance
  // docs) so a second launch is caught before anything else initializes.
  #[cfg(desktop)]
  {
    builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
      if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
      }
    }));
  }

  builder
    .plugin(tauri_plugin_http::init())
    .plugin(tauri_plugin_notification::init())
    .plugin(tauri_plugin_dialog::init())
    .plugin(tauri_plugin_fs::init())
    .plugin(tauri_plugin_updater::Builder::new().build())
    .plugin(tauri_plugin_process::init())
    .setup(|app| {
      if cfg!(debug_assertions) {
        app.handle().plugin(
          tauri_plugin_log::Builder::default()
            .level(log::LevelFilter::Info)
            .build(),
        )?;
      }
      let menu = build_app_menu(app.handle())?;
      app.set_menu(menu)?;
      app.on_menu_event(|app, event| on_app_menu_event(app, event.id().0.as_str()));
      build_tray(app.handle())?;
      // The tray's own "Hide" item is not the only way to minimize-to-tray:
      // the native close button (titlebar X / Alt-F4 / Cmd-W) must do the same,
      // not destroy the window and exit the whole process (Tauri's default for
      // the only window) — that would silently stop price-alert monitoring
      // instead of backgrounding it, contradicting build_tray's documented
      // intent. Quitting for real still goes through the tray/menu's
      // PredefinedMenuItem::quit / "tray-quit", which call app.exit()
      // directly and never route through this handler.
      if let Some(window) = app.get_webview_window("main") {
        let win = window.clone();
        window.on_window_event(move |event| {
          if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = win.hide();
          }
        });
      }
      Ok(())
    })
    .run(tauri::generate_context!())
    .expect("error while running tauri application");
}
