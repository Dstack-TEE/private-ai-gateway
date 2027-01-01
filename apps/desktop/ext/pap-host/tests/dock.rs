#[cfg(target_os = "macos")]
#[path = "../src/dock.rs"]
mod dock;

#[cfg(target_os = "macos")]
fn main() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy as Policy};

    let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    assert!(app.setActivationPolicy(Policy::Regular));
    for _ in 0..2 {
        dock::set_dock_visible(false).unwrap();
        assert_eq!(app.activationPolicy(), Policy::Accessory);
        dock::set_dock_visible(true).unwrap();
        assert_eq!(app.activationPolicy(), Policy::Regular);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}
