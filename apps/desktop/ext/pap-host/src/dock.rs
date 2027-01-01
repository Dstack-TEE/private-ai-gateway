/// NSH's manifest sets the initial policy. Only a window closed to the menu
/// bar should leave the Dock. Minimize and Hide keep their normal behavior.
pub fn set_dock_visible(visible: bool) -> Result<(), &'static str> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy as Policy};

    let mtm = MainThreadMarker::new().ok_or("Dock changes require the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    let policy = if visible {
        Policy::Regular
    } else {
        Policy::Accessory
    };
    let current = app.activationPolicy();
    // Respect the background policy used by the native test runner.
    if current != Policy::Prohibited && current != policy && !app.setActivationPolicy(policy) {
        return Err("macOS declined the Dock change");
    }
    Ok(())
}
