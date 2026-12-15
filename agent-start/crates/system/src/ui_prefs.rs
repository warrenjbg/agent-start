//! Windows' display preferences the window honours: "Animation effects" (Settings > Accessibility > Visual effects).

/// Animation effects on (SPI_GETCLIENTAREAANIMATION). Unknown counts as on, Windows' default.
#[cfg(windows)]
pub fn animations_on() -> bool {
    use windows::core::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = BOOL(1);
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer given, which lives for the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut BOOL as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}

#[cfg(not(windows))]
pub fn animations_on() -> bool {
    true
}

/// The window frame's colours (DWM): dark title-bar mode, caption, border and caption-text colours (0xRRGGBB),
/// rounded corners; and no maximise button (the window has a fixed width and follows its content's height).
/// Called again when the theme changes, and each second (cheap) in case the window's style was reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub dark: bool,
    pub caption: u32,
    pub border: u32,
    pub text: u32,
}

/// COLORREF is 0x00BBGGRR.
fn colorref(rgb: u32) -> u32 {
    ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff)
}

#[cfg(windows)]
pub fn style_frame(hwnd: isize, f: Frame) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::core::BOOL;
    let h = HWND(hwnd as *mut core::ffi::c_void);
    let dark = BOOL::from(f.dark);
    let corner = DWMWCP_ROUND;
    let (cap, bor, txt) = (colorref(f.caption), colorref(f.border), colorref(f.text));
    // SAFETY: each call passes a pointer to a local of the attribute's documented size, valid for the call; a
    // window that is gone or an older Windows only makes the call fail, which is ignored.
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &cap as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &bor as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_TEXT_COLOR, &txt as *const _ as _, 4);
    }
    no_maximize(hwnd);
}

/// Take the maximise button away (only when it is there: the frame is redrawn once).
#[cfg(windows)]
pub fn no_maximize(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SetWindowLongPtrW, SetWindowPos, WS_MAXIMIZEBOX,
    };
    let h = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain style reads / writes on our own window handle; a stale handle only makes them fail.
    unsafe {
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let max = WS_MAXIMIZEBOX.0 as isize;
        if style & max != 0 {
            SetWindowLongPtrW(h, GWL_STYLE, style & !max);
            let _ = SetWindowPos(h, None, 0, 0, 0, 0,
                                 SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

#[cfg(not(windows))]
pub fn style_frame(_hwnd: isize, _f: Frame) {}

#[cfg(not(windows))]
pub fn no_maximize(_hwnd: isize) {}

#[cfg(test)]
mod tests {
    #[test]
    fn colorref_is_bgr() {
        assert_eq!(super::colorref(0x16171d), 0x1d1716);
        assert_eq!(super::colorref(0xe1e2e9), 0xe9e2e1);
    }
}
