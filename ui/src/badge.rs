//! The app's icon in the Dock on macOS, and the badge on it, which mods set
//! with `setBadge`: only the app's own process can draw them. Other platforms
//! keep no badge for now; the call is accepted and does nothing there.

use std::cell::RefCell;

thread_local! {
    static SHOWN: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Shows `text` on the app icon; `None` or blank clears it. Runs on the UI thread.
pub fn set(text: Option<&str>) {
    let text = text.map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    let changed = SHOWN.with_borrow_mut(|shown| {
        if *shown == text {
            return false;
        }
        shown.clone_from(&text);
        true
    });
    if changed {
        platform::set(text.as_deref());
    }
}

/// Shows egregore's icon in the Dock. Runs on the UI thread.
pub fn set_app_icon() {
    platform::set_app_icon();
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{NSData, NSString};

    // The program has no `.app` around it for macOS to read an icon from.
    pub fn set_app_icon() {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let png = NSData::with_bytes(include_bytes!("../assets/icons/egregore.png"));
        let icon = NSImage::initWithData(NSImage::alloc(), &png);
        // SAFETY: AppKit accepts any image here, and `None` restores the default icon.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(icon.as_deref()) };
    }

    pub fn set(text: Option<&str>) {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("setBadge off the main thread");
            return;
        };
        let tile = NSApplication::sharedApplication(mtm).dockTile();
        tile.setBadgeLabel(text.map(NSString::from_str).as_deref());
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn set_app_icon() {}
    pub fn set(_text: Option<&str>) {}
}
