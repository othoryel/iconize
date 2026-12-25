mod catalog;
mod config;
mod core;
mod gui;
mod history;
mod library;
mod palette;
mod providers;
mod studio;
mod tray;

use core::Paths;
use std::path::Path;

const USAGE: &str = r#"Usage: iconize [COMMAND]

Give any Linux app its own icon.

Commands:
  gui                          open the graphical interface (default)
  list                         list installed apps and their icons
  set APP ICON [--scale N]     set a custom icon for an app
  reset APP                    remove the custom icon of one app
  reset-all                    remove every custom icon
  sync                         rewrite managed .desktop entries from the config
  import-shima [PATH]          import overrides from a Shima/Ryoku shell.json
  search QUERY... [--limit N]  search online icons or @author
  doctor [--json]              check tray integration health
  tray [status]                show tray backend and health
  tray list                    list live tray items
  tray heal                    repair tray integration after a system update
  tray set APP ICON [--scale N] [--name NAME]
                               set a custom tray icon
  tray reset APP               remove a custom tray icon
  undo                         undo the last change
  history [restore ID]         show change history or restore an entry
  packs list                   list saved icon packs
  packs save NAME              save current icons as a pack
  packs apply NAME             apply a saved icon pack
  packs delete NAME            delete a saved icon pack
  packs export NAME DEST       export a pack to a file
  packs import SRC             import a pack from a file
  favorites list               list favorite icons
  favorites add PATH [TITLE]   add an icon to favorites
  favorites remove PATH        remove an icon from favorites
  palette status               show palette colours and targets
  palette enable TARGET        enable the palette for a target
  palette disable TARGET       disable the palette for a target
  palette install              install the palette integration
  palette heal                 repair the palette integration

Options:
  -h, --help                   show this help
  -V, --version                show the version
"#;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&args));
}

fn usage_error() -> i32 {
    eprint!("{USAGE}");
    2
}

fn op_error(error: impl std::fmt::Display) -> i32 {
    eprintln!("error: {error}");
    1
}

fn is_flag(arg: &str) -> bool {
    arg.len() > 1 && arg.starts_with('-')
}

fn run(args: &[String]) -> i32 {
    let command = args.first().map(String::as_str);
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match command {
        None => gui::run(Paths::from_env()),
        Some("gui") if rest.is_empty() => gui::run(Paths::from_env()),
        Some("--version") | Some("-V") if rest.is_empty() => {
            println!("Iconize {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("--help") | Some("-h") if rest.is_empty() => {
            print!("{USAGE}");
            0
        }
        Some("list") if rest.is_empty() => cmd_list(),
        Some("set") => cmd_set(rest),
        Some("reset") => match rest {
            [app] if !is_flag(app) => cmd_reset(app),
            _ => usage_error(),
        },
        Some("reset-all") if rest.is_empty() => cmd_reset_all(),
        Some("sync") if rest.is_empty() => cmd_sync(),
        Some("import-shima") => match rest {
            [] => cmd_import_shima(None),
            [path] if !is_flag(path) => cmd_import_shima(Some(path)),
            _ => usage_error(),
        },
        Some("search") => cmd_search(rest),
        Some("doctor") => match rest {
            [] => cmd_doctor(false),
            [flag] if flag == "--json" => cmd_doctor(true),
            _ => usage_error(),
        },
        Some("tray") => cmd_tray(rest),
        Some("undo") if rest.is_empty() => cmd_undo(),
        Some("history") => cmd_history(rest),
        Some("packs") => cmd_packs(rest),
        Some("favorites") => cmd_favorites(rest),
        Some("palette") => cmd_palette(rest),
        _ => usage_error(),
    }
}

fn parse_scale(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|scale| scale.is_finite())
}

fn parse_set_args(args: &[String], allow_name: bool) -> Option<(Vec<&str>, f64, Option<String>)> {
    let mut positional: Vec<&str> = Vec::new();
    let mut scale = 1.0_f64;
    let mut name: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--scale" {
            index += 1;
            scale = parse_scale(args.get(index)?)?;
        } else if let Some(value) = arg.strip_prefix("--scale=") {
            scale = parse_scale(value)?;
        } else if allow_name && arg == "--name" {
            index += 1;
            name = Some(args.get(index)?.clone());
        } else if allow_name {
            match arg.strip_prefix("--name=") {
                Some(value) => name = Some(value.to_owned()),
                None if is_flag(arg) => return None,
                None => positional.push(arg),
            }
        } else if is_flag(arg) {
            return None;
        } else {
            positional.push(arg);
        }
        index += 1;
    }
    Some((positional, scale, name))
}

fn cmd_list() -> i32 {
    let paths = Paths::from_env();
    let config = match core::load_config(&paths) {
        Ok(config) => config,
        Err(error) => return op_error(error),
    };
    for app in core::list_apps(&paths) {
        let custom = config.get_string("overrides", &app.app_id);
        let studio_app = studio::StudioApp {
            app_id: app.app_id,
            name: app.name,
            icon: app.original_icon.clone(),
            original_icon: app.original_icon,
        };
        println!(
            "{}",
            studio::format_app_line(&studio_app, custom.as_deref())
        );
    }
    0
}

fn cmd_set(args: &[String]) -> i32 {
    let Some((positional, scale, _)) = parse_set_args(args, false) else {
        return usage_error();
    };
    let [app, icon] = positional[..] else {
        return usage_error();
    };
    let paths = Paths::from_env();
    let result = studio::ensure_dock_after(
        || core::set_override(app, icon, scale, &paths),
        || {
            if let Err(error) = palette::ensure_dock(&paths) {
                eprintln!("warning: {error}");
            }
        },
    );
    match result {
        Ok(prepared) => {
            println!("set {app} -> {prepared}");
            0
        }
        Err(error) => op_error(error),
    }
}

fn cmd_reset(app: &str) -> i32 {
    let paths = Paths::from_env();
    match core::reset_override(app, &paths) {
        Ok(()) => {
            println!("reset {app}");
            0
        }
        Err(error) => op_error(error),
    }
}

fn refresh_tray(paths: &Paths) -> Result<(), String> {
    if !tray::status(paths).supported {
        return Ok(());
    }
    tray::install(paths)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn cmd_reset_all() -> i32 {
    let paths = Paths::from_env();
    match core::reset_all(&paths) {
        Ok(()) => match refresh_tray(&paths) {
            Ok(_) => {
                println!("all custom icons removed");
                0
            }
            Err(error) => {
                eprintln!("error: all custom icons removed, but tray integration failed: {error}");
                1
            }
        },
        Err(error) => op_error(error),
    }
}

fn cmd_sync() -> i32 {
    let paths = Paths::from_env();
    let mut config = match core::load_config(&paths) {
        Ok(config) => config,
        Err(error) => return op_error(error),
    };
    let errors = core::sync(&mut config, &paths);
    for error in &errors {
        eprintln!("warning: {error}");
    }
    if errors.is_empty() {
        println!("sync done");
        0
    } else {
        1
    }
}

fn cmd_import_shima(path: Option<&str>) -> i32 {
    let paths = Paths::from_env();
    match core::import_shima(path.map(Path::new), &paths) {
        Ok(count) => {
            println!("imported {count} override(s) from Shima");
            0
        }
        Err(error) => op_error(error),
    }
}

fn cmd_search(args: &[String]) -> i32 {
    let mut query: Vec<&str> = Vec::new();
    let mut limit = 12_usize;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--limit" {
            index += 1;
            match args
                .get(index)
                .and_then(|value| value.parse::<usize>().ok())
            {
                Some(value) => limit = value,
                None => return usage_error(),
            }
        } else if let Some(value) = arg.strip_prefix("--limit=") {
            match value.parse::<usize>() {
                Ok(value) => limit = value,
                Err(_) => return usage_error(),
            }
        } else if is_flag(arg) {
            return usage_error();
        } else {
            query.push(arg);
        }
        index += 1;
    }
    if query.is_empty() {
        return usage_error();
    }
    let paths = Paths::from_env();
    match providers::search_all(&query.join(" "), limit, &paths) {
        Ok(hits) if hits.is_empty() => {
            println!("nothing found (a source may be unreachable)");
            1
        }
        Ok(hits) => {
            for hit in &hits {
                println!(
                    "{}\t{}\t{}\t{}",
                    hit.provider, hit.title, hit.subtitle, hit.download_url
                );
            }
            0
        }
        Err(error) => op_error(error),
    }
}

fn tray_healthy(status: &tray::TrayStatus) -> bool {
    status.supported && status.connected && !status.stale && !status.conflict
}

fn print_tray_status(status: &tray::TrayStatus) -> bool {
    println!("backend: {}", status.backend.as_deref().unwrap_or("none"));
    println!("desktop: {}", status.desktop);
    println!("supported: {}", if status.supported { "yes" } else { "no" });
    println!("connected: {}", if status.connected { "yes" } else { "no" });
    if status.backend.as_deref() == Some("ryoku") {
        println!("overlay: {}", status.overlay);
        println!(
            "overlay installed: {}",
            if status.overlay_installed {
                "yes"
            } else {
                "no"
            }
        );
        println!("stale: {}", if status.stale { "yes" } else { "no" });
        println!("conflict: {}", if status.conflict { "yes" } else { "no" });
    }
    if !status.error.is_empty() {
        println!("error: {}", status.error);
    }
    let healthy = tray_healthy(status);
    if !healthy && status.backend.as_deref() == Some("ryoku") && !status.conflict {
        println!("hint: run iconize tray heal");
    }
    healthy
}

fn cmd_doctor(json: bool) -> i32 {
    let paths = Paths::from_env();
    let status = tray::status(&paths);
    let healthy = tray_healthy(&status);
    if !json {
        print_tray_status(&status);
    }
    let items_result = tray::current_items(&paths);
    let items_error = match &items_result {
        Ok(_) => None,
        Err(error) => Some(error.to_string()),
    };
    if !json {
        if let Some(error) = &items_error {
            println!("tray items: unavailable ({error})");
            return 1;
        }
    }
    let config = match core::load_config(&paths) {
        Ok(config) => config,
        Err(error) if json => {
            let config_error = error.to_string();
            let error = match &items_error {
                None => config_error,
                Some(items_error) => {
                    format!("{config_error}; tray items unavailable ({items_error})")
                }
            };
            let report = serde_json::json!({
                "backend": status.backend,
                "desktop": status.desktop,
                "supported": status.supported,
                "connected": status.connected,
                "overlay": status.overlay,
                "overlay_installed": status.overlay_installed,
                "stale": status.stale,
                "conflict": status.conflict,
                "error": error,
                "palette": {},
                "tray_items": [],
            });
            println!("{report}");
            return 1;
        }
        Err(error) => return op_error(error),
    };
    let settings = palette::settings(&config);
    let palette_rows: Vec<(&str, bool, bool)> = palette::targets(&paths)
        .iter()
        .map(|target| {
            (
                target.key,
                settings.get(target.key).copied().unwrap_or(false),
                palette::available(&target.path),
            )
        })
        .collect();
    if json {
        let live = match &items_result {
            Ok(items) => tray::live_apps(items, &config),
            Err(_) => Vec::new(),
        };
        let mut palette_map = serde_json::Map::new();
        for (key, enabled, available) in &palette_rows {
            palette_map.insert(
                (*key).to_owned(),
                serde_json::json!({ "enabled": enabled, "available": available }),
            );
        }
        let error = match &items_error {
            None => status.error.clone(),
            Some(items_error) if status.error.is_empty() => {
                format!("tray items unavailable ({items_error})")
            }
            Some(items_error) => {
                format!("{}; tray items unavailable ({items_error})", status.error)
            }
        };
        let report = serde_json::json!({
            "backend": status.backend,
            "desktop": status.desktop,
            "supported": status.supported,
            "connected": status.connected,
            "overlay": status.overlay,
            "overlay_installed": status.overlay_installed,
            "stale": status.stale,
            "conflict": status.conflict,
            "error": error,
            "palette": palette_map,
            "tray_items": live.iter().map(|app| serde_json::json!({
                "app_id": app.app_id,
                "name": app.name,
                "capability": app.capability,
            })).collect::<Vec<_>>(),
        });
        println!("{report}");
        return if healthy && items_error.is_none() {
            0
        } else {
            1
        };
    }
    let studio_settings = studio::palette_settings(&config);
    for line in studio::palette_status_lines(&studio_settings, |target| {
        palette_rows
            .iter()
            .find(|(key, _, _)| *key == target)
            .map(|(_, _, available)| *available)
            .unwrap_or(false)
    }) {
        println!("{line}");
    }
    match items_result {
        Ok(items) => {
            println!("tray items: {}", items.len());
            for app in tray::live_apps(&items, &config) {
                println!("{}\t{}\t{}", app.app_id, app.name, app.capability);
            }
            if healthy {
                0
            } else {
                1
            }
        }
        Err(_) => 1,
    }
}

fn tray_identity(
    paths: &Paths,
    app_id: &str,
    name: Option<&str>,
) -> Result<(String, String), String> {
    let config = core::load_config(paths).map_err(|error| error.to_string())?;
    let wanted = app_id.to_lowercase();
    let items = tray::current_items(paths).unwrap_or_else(|_| Vec::new());
    for app in tray::live_apps(&items, &config) {
        if app.app_id.to_lowercase() == wanted {
            let display = name.filter(|value| !value.is_empty()).unwrap_or(&app.name);
            return Ok((app.app_id, display.to_owned()));
        }
    }
    if let Some(overrides) = config
        .section("trayIcons")
        .and_then(|section| section.get("overrides"))
        .and_then(|value| value.as_object())
    {
        for key in overrides.keys() {
            if key.to_lowercase() == wanted {
                let display = name.filter(|value| !value.is_empty()).unwrap_or(key);
                return Ok((key.clone(), display.to_owned()));
            }
        }
    }
    let display = name.filter(|value| !value.is_empty()).unwrap_or(app_id);
    Ok((app_id.to_owned(), display.to_owned()))
}

fn cmd_tray(args: &[String]) -> i32 {
    match args {
        [] => cmd_tray_status(),
        [action] if action == "status" => cmd_tray_status(),
        [action] if action == "list" => cmd_tray_list(),
        [action] if action == "heal" => cmd_tray_heal(),
        [action, rest @ ..] if action == "set" => cmd_tray_set(rest),
        [action, app] if action == "reset" && !is_flag(app) => cmd_tray_reset(app),
        _ => usage_error(),
    }
}

fn cmd_tray_status() -> i32 {
    let paths = Paths::from_env();
    if print_tray_status(&tray::status(&paths)) {
        0
    } else {
        1
    }
}

fn cmd_tray_list() -> i32 {
    let paths = Paths::from_env();
    let items = match tray::current_items(&paths) {
        Ok(items) => items,
        Err(error) => return op_error(error),
    };
    let config = match core::load_config(&paths) {
        Ok(config) => config,
        Err(error) => return op_error(error),
    };
    for app in tray::live_apps(&items, &config) {
        println!(
            "{}\t{}\t{}\t{}",
            app.app_id, app.name, app.capability, app.icon
        );
    }
    0
}

fn cmd_tray_heal() -> i32 {
    let paths = Paths::from_env();
    match tray::heal(&paths) {
        Ok(true) => {
            println!("tray integration healed");
            0
        }
        Ok(false) => {
            println!("tray integration already healthy");
            0
        }
        Err(error) => op_error(error),
    }
}

fn cmd_tray_set(args: &[String]) -> i32 {
    let Some((positional, scale, name)) = parse_set_args(args, true) else {
        return usage_error();
    };
    let [app, icon] = positional[..] else {
        return usage_error();
    };
    let paths = Paths::from_env();
    let (key, display) = match tray_identity(&paths, app, name.as_deref()) {
        Ok(identity) => identity,
        Err(error) => return op_error(error),
    };
    let aliases = tray::aliases(&key, &display);
    match core::set_tray(&key, icon, scale, aliases, &paths) {
        Ok(prepared) => match tray::install(&paths) {
            Ok(_) => {
                println!("set tray {key} -> {prepared}");
                0
            }
            Err(error) => op_error(error),
        },
        Err(error) => op_error(error),
    }
}

fn cmd_tray_reset(app: &str) -> i32 {
    let paths = Paths::from_env();
    let (key, _) = match tray_identity(&paths, app, None) {
        Ok(identity) => identity,
        Err(error) => return op_error(error),
    };
    match core::reset_tray(&key, &paths) {
        Ok(()) => match tray::install(&paths) {
            Ok(_) => {
                println!("reset tray {key}");
                0
            }
            Err(error) => op_error(error),
        },
        Err(error) => op_error(error),
    }
}

fn cmd_undo() -> i32 {
    let paths = Paths::from_env();
    match library::undo(&paths) {
        Ok(true) => match refresh_tray(&paths) {
            Ok(_) => {
                println!("undone last change");
                0
            }
            Err(error) => {
                eprintln!("error: undone last change, but tray integration failed: {error}");
                1
            }
        },
        Ok(false) => {
            println!("nothing to undo");
            0
        }
        Err(error) => op_error(error),
    }
}

fn cmd_history(args: &[String]) -> i32 {
    let paths = Paths::from_env();
    match args {
        [] => match library::history(&paths) {
            Ok(entries) => {
                for entry in &entries {
                    println!("{}\t{}\t{}", entry.id, entry.created_at, entry.title);
                }
                0
            }
            Err(error) => op_error(error),
        },
        [action, id] if action == "restore" && !is_flag(id) => {
            match library::restore_history(&paths, id) {
                Ok(()) => {
                    match refresh_tray(&paths) {
                        Ok(_) => {
                            println!("restored history {id}");
                            0
                        }
                        Err(error) => {
                            eprintln!("error: restored history {id}, but tray integration failed: {error}");
                            1
                        }
                    }
                }
                Err(error) => op_error(error),
            }
        }
        _ => usage_error(),
    }
}

fn cmd_packs(args: &[String]) -> i32 {
    let paths = Paths::from_env();
    match args {
        [action] if action == "list" => match library::packs(&paths) {
            Ok(packs) => {
                for pack in &packs {
                    println!("{}\t{}", pack.name, pack.entries);
                }
                0
            }
            Err(error) => op_error(error),
        },
        [action, name] if action == "save" && !is_flag(name) => {
            match library::save_pack(&paths, name) {
                Ok(()) => {
                    println!("saved pack {name}");
                    0
                }
                Err(error) => op_error(error),
            }
        }
        [action, name] if action == "apply" && !is_flag(name) => {
            match library::apply_pack(&paths, name, None) {
                Ok(count) => match refresh_tray(&paths) {
                    Ok(_) => {
                        println!("applied pack {name} ({count} override(s))");
                        0
                    }
                    Err(error) => {
                        eprintln!(
                            "error: applied pack {name}, but tray integration failed: {error}"
                        );
                        1
                    }
                },
                Err(error) => op_error(error),
            }
        }
        [action, name] if action == "delete" && !is_flag(name) => {
            match library::delete_pack(&paths, name) {
                Ok(()) => {
                    println!("deleted pack {name}");
                    0
                }
                Err(error) => op_error(error),
            }
        }
        [action, name, dest] if action == "export" && !is_flag(name) && !is_flag(dest) => {
            match library::export_pack(&paths, name, Path::new(dest)) {
                Ok(()) => {
                    println!("exported pack {name} -> {dest}");
                    0
                }
                Err(error) => op_error(error),
            }
        }
        [action, src] if action == "import" && !is_flag(src) => {
            match library::import_pack(&paths, Path::new(src)) {
                Ok(name) => {
                    println!("imported pack {name}");
                    0
                }
                Err(error) => op_error(error),
            }
        }
        _ => usage_error(),
    }
}

fn cmd_favorites(args: &[String]) -> i32 {
    let paths = Paths::from_env();
    match args {
        [action] if action == "list" => match library::favorites(&paths) {
            Ok(favorites) => {
                for favorite in &favorites {
                    println!("{}\t{}\t{}", favorite.path, favorite.title, favorite.source);
                }
                0
            }
            Err(error) => op_error(error),
        },
        [action, path] if action == "add" && !is_flag(path) => cmd_favorite_add(&paths, path, ""),
        [action, path, title] if action == "add" && !is_flag(path) && !is_flag(title) => {
            cmd_favorite_add(&paths, path, title)
        }
        [action, path] if action == "remove" && !is_flag(path) => {
            match library::remove_favorite(&paths, path) {
                Ok(()) => {
                    println!("removed favorite {path}");
                    0
                }
                Err(error) => op_error(error),
            }
        }
        _ => usage_error(),
    }
}

fn cmd_favorite_add(paths: &Paths, path: &str, title: &str) -> i32 {
    match library::add_favorite(paths, path, title, "") {
        Ok(()) => {
            println!("added favorite {path}");
            0
        }
        Err(error) => op_error(error),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PaletteCommand<'a> {
    Status,
    Enable(&'a str),
    Disable(&'a str),
    Install,
    Heal,
}

/// Parse `palette` arguments. `target_keys` is the actual target list from
/// `palette::targets`, so an unknown target is a usage error here, before
/// the config is loaded or changed.
fn parse_palette_args<'a>(args: &'a [String], target_keys: &[&str]) -> Option<PaletteCommand<'a>> {
    match args {
        [] => Some(PaletteCommand::Status),
        [action] if action == "status" => Some(PaletteCommand::Status),
        [action, target]
            if action == "enable" && !is_flag(target) && target_keys.contains(&target.as_str()) =>
        {
            Some(PaletteCommand::Enable(target))
        }
        [action, target]
            if action == "disable"
                && !is_flag(target)
                && target_keys.contains(&target.as_str()) =>
        {
            Some(PaletteCommand::Disable(target))
        }
        [action] if action == "install" => Some(PaletteCommand::Install),
        [action] if action == "heal" => Some(PaletteCommand::Heal),
        _ => None,
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn cmd_palette(args: &[String]) -> i32 {
    let paths = Paths::from_env();
    let targets = palette::targets(&paths);
    let target_keys: Vec<&str> = targets.iter().map(|target| target.key).collect();
    let Some(command) = parse_palette_args(args, &target_keys) else {
        return usage_error();
    };
    match command {
        PaletteCommand::Status => cmd_palette_status(&paths, &targets),
        PaletteCommand::Enable(target) => cmd_palette_set(&paths, target, true),
        PaletteCommand::Disable(target) => cmd_palette_set(&paths, target, false),
        PaletteCommand::Install => cmd_palette_apply(&paths, false),
        PaletteCommand::Heal => cmd_palette_apply(&paths, true),
    }
}

fn cmd_palette_status(paths: &Paths, targets: &[palette::PaletteTarget]) -> i32 {
    let config = match core::load_config(paths) {
        Ok(config) => config,
        Err(error) => return op_error(error),
    };
    println!("colors\t{}", palette::colors(&config).join("\t"));
    let settings = palette::settings(&config);
    for target in targets {
        let enabled = settings.get(target.key).copied().unwrap_or(false);
        println!(
            "{}\t{}\tenabled: {}\tavailable: {}",
            target.key,
            target.label,
            yes_no(enabled),
            yes_no(palette::available(&target.path))
        );
    }
    0
}

fn cmd_palette_set(paths: &Paths, target: &str, enabled: bool) -> i32 {
    let mut config = match core::load_config(paths) {
        Ok(config) => config,
        Err(error) => return op_error(error),
    };
    if enabled {
        let available = palette::targets(paths)
            .iter()
            .find(|candidate| candidate.key == target)
            .map(|candidate| palette::available(&candidate.path))
            .unwrap_or(false);
        if !available {
            return op_error(format!(
                "palette target {target} is unavailable on this machine"
            ));
        }
    }
    if let Err(error) = palette::set_setting(&mut config, target, enabled) {
        return op_error(error);
    }
    if let Err(error) = core::save_config(&config, paths) {
        return op_error(error);
    }
    let state = if enabled { "enabled" } else { "disabled" };
    // The setting is saved first because `install` reloads the config from
    // disk; a failed install therefore leaves the saved setting in place.
    match palette::install(paths) {
        Ok(changed) => {
            println!(
                "palette {target} {state} ({})",
                if changed { "changed" } else { "unchanged" }
            );
            0
        }
        Err(error) => {
            eprintln!("error: palette {target} {state} setting saved, but install failed: {error}");
            1
        }
    }
}

fn cmd_palette_apply(paths: &Paths, heal: bool) -> i32 {
    if !heal {
        let config = match core::load_config(paths) {
            Ok(config) => config,
            Err(error) => return op_error(error),
        };
        let settings = palette::settings(&config);
        let unavailable: Vec<&str> = palette::targets(paths)
            .iter()
            .filter(|target| {
                settings.get(target.key).copied().unwrap_or(false)
                    && !palette::available(&target.path)
            })
            .map(|target| target.key)
            .collect();
        if !unavailable.is_empty() {
            return op_error(format!(
                "palette targets unavailable on this machine: {}",
                unavailable.join(", ")
            ));
        }
    }
    let (action, result) = if heal {
        ("heal", palette::heal(paths))
    } else {
        ("install", palette::install(paths))
    };
    match result {
        Ok(changed) => {
            println!(
                "palette {action}: {}",
                if changed { "changed" } else { "unchanged" }
            );
            0
        }
        Err(error) => op_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn palette_args_accept_valid_forms() {
        let keys = ["dock", "tray", "panel"];
        assert_eq!(
            parse_palette_args(&strings(&[]), &keys),
            Some(PaletteCommand::Status)
        );
        assert_eq!(
            parse_palette_args(&strings(&["status"]), &keys),
            Some(PaletteCommand::Status)
        );
        assert_eq!(
            parse_palette_args(&strings(&["enable", "dock"]), &keys),
            Some(PaletteCommand::Enable("dock"))
        );
        assert_eq!(
            parse_palette_args(&strings(&["disable", "panel"]), &keys),
            Some(PaletteCommand::Disable("panel"))
        );
        assert_eq!(
            parse_palette_args(&strings(&["install"]), &keys),
            Some(PaletteCommand::Install)
        );
        assert_eq!(
            parse_palette_args(&strings(&["heal"]), &keys),
            Some(PaletteCommand::Heal)
        );
    }

    #[test]
    fn palette_args_reject_invalid_forms() {
        let keys = ["dock", "tray", "panel"];
        for args in [
            strings(&["bogus"]),
            strings(&["--help"]),
            strings(&["status", "extra"]),
            strings(&["enable"]),
            strings(&["disable"]),
            strings(&["enable", "--dock"]),
            strings(&["disable", "-t"]),
            strings(&["enable", "bogus"]),
            strings(&["enable", "discrete"]),
            strings(&["enable", "dock", "extra"]),
            strings(&["install", "extra"]),
            strings(&["heal", "dock"]),
        ] {
            assert_eq!(parse_palette_args(&args, &keys), None, "{args:?}");
        }
    }
}
