//! Start at login (`auto-launch`: XDG autostart entry, LaunchAgent, registry Run key).

fn handle() -> Option<auto_launch::AutoLaunch> {
    let exe = std::env::current_exe().ok()?;
    let start = ndm_install::start::how_to_start(&exe);
    // Start hidden in the tray; the daemon is started by the app on demand.
    let mut args = start.args.to_vec();
    args.push("--background");
    auto_launch::AutoLaunchBuilder::new()
        .set_app_name("NDM")
        .set_app_path(start.program.to_str()?)
        .set_args(&args)
        .build()
        .ok()
}

/// Is NDM set to start when the person signs in?
pub fn enabled() -> bool {
    handle().and_then(|h| h.is_enabled().ok()).unwrap_or(false)
}

/// Turn start-at-login on or off.
pub fn set(on: bool) -> Result<(), String> {
    let h = handle().ok_or_else(|| "Couldn't find NDM's own location.".to_owned())?;
    let r = if on { h.enable() } else { h.disable() };
    r.map_err(|e| e.to_string())
}
