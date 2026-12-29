//! Tells the user what the OS must allow before screen view and input control can work.

#[cfg(target_os = "macos")]
mod mac {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }

    pub fn screen() -> bool {
        unsafe { CGPreflightScreenCaptureAccess() }
    }
    /// Shows the system prompt once and adds the app to the list in System Settings.
    pub fn request_screen() {
        unsafe { CGRequestScreenCaptureAccess() };
    }
    pub fn accessibility() -> bool {
        unsafe { AXIsProcessTrusted() != 0 }
    }
}

/// Without this macOS returns only the wallpaper instead of failing, so capture must check first.
pub fn screen_allowed() -> bool {
    #[cfg(target_os = "macos")]
    return mac::screen();
    #[cfg(not(target_os = "macos"))]
    true
}

pub fn input_allowed() -> bool {
    #[cfg(target_os = "macos")]
    return mac::accessibility();
    #[cfg(not(target_os = "macos"))]
    true
}

pub fn report(prompt: bool) {
    println!("\nPulse Remote needs:\n  - Screen capture, to show this screen in your dashboard\n  - Input control, for Control Mode (mouse and keyboard)\n  - A shell, for the remote terminal (runs as your user)\n");

    #[cfg(target_os = "macos")]
    {
        if prompt && !mac::screen() {
            mac::request_screen();
        }
        let mark = |ok| if ok { "granted" } else { "MISSING" };
        println!("  Screen Recording: {}", mark(mac::screen()));
        println!("  Accessibility:    {}", mark(mac::accessibility()));
        if !mac::screen() || !mac::accessibility() {
            println!(
                "\nOpen System Settings > Privacy & Security and enable your TERMINAL APP (macOS\n\
                 grants the permission to the app that launched pulse-agent) under both:\n\
                 \x20 open 'x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture'\n\
                 \x20 open 'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility'\n\
                 Then quit and reopen the terminal, and run `pulse-agent permissions` to check.\n\
                 The background service (`pulse-agent start`) is a separate app to macOS: also\n\
                 allow `pulse-agent` under both, then run `pulse-agent stop` and `start` again.\n\
                 The terminal view works without either permission."
            );
        }
    }

    #[cfg(target_os = "linux")]
    {
        let _ = prompt;
        let var = |k| std::env::var(k).unwrap_or_default();
        if var("XDG_SESSION_TYPE") == "wayland" || !var("WAYLAND_DISPLAY").is_empty() {
            println!(
                "  Display server: Wayland. Screen capture may ask for approval on this machine or fail,\n\
                 \x20 and input control only reaches XWayland apps. Log in to an X11 (Xorg) session for full support."
            );
        } else if var("DISPLAY").is_empty() {
            println!("  Display server: none found (DISPLAY is unset). Only the terminal will work.");
        } else {
            println!("  Display server: X11. No extra permission needed.");
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = prompt;
        println!(
            "  No permission prompt is needed. Windows blocks input to apps running as Administrator\n\
             \x20 and to the UAC and lock screens unless pulse-agent is itself elevated."
        );
    }
    println!();
}
