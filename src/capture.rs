use std::ffi::c_void;
use std::ptr;

use jpeg_encoder::{ColorType, Encoder};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW, HBITMAP,
    HDC, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, EnumWindows, GWL_EXSTYLE, GetCursorInfo,
    GetIconInfo, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, ICONINFO, IsIconic, IsWindow, IsWindowVisible,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_TOOLWINDOW,
};

const MONITORINFOF_PRIMARY: u32 = 1;
const PW_RENDERFULLCONTENT: u32 = 0x00000002;
const CURSOR_PATCH_SIZE: i32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Monitor,
    Window,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub id: String,
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionPreset {
    Native,
    P1080,
    P720,
    P540,
}

impl ResolutionPreset {
    pub fn max_height(self) -> Option<i32> {
        match self {
            ResolutionPreset::Native => None,
            ResolutionPreset::P1080 => Some(1080),
            ResolutionPreset::P720 => Some(720),
            ResolutionPreset::P540 => Some(540),
        }
    }
}

pub fn enumerate_displays() -> Vec<DisplayInfo> {
    let mut raw: Vec<(i32, i32, i32, i32, bool)> = Vec::new();
    unsafe {
        let ptr_vec = &mut raw as *mut Vec<(i32, i32, i32, i32, bool)> as LPARAM;
        EnumDisplayMonitors(ptr::null_mut(), ptr::null(), Some(monitor_enum_cb), ptr_vec);
    }

    raw.sort_by(|a, b| b.4.cmp(&a.4).then_with(|| a.0.cmp(&b.0)).then_with(|| a.1.cmp(&b.1)));

    let mut out = Vec::new();
    for (idx, (x, y, w, h, primary)) in raw.iter().enumerate() {
        out.push(DisplayInfo {
            id: format!("display-{}", idx + 1),
            label: format!("Monitor {} ({}×{})", idx + 1, w, h),
            x: *x,
            y: *y,
            width: *w,
            height: *h,
            is_primary: *primary,
        });
    }

    if out.len() > 1 {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw > 0 && vh > 0 {
                out.push(DisplayInfo {
                    id: String::from("all"),
                    label: format!("All ({}×{})", vw, vh),
                    x: vx,
                    y: vy,
                    width: vw,
                    height: vh,
                    is_primary: false,
                });
            }
        }
    }

    if out.is_empty() {
        out.push(DisplayInfo {
            id: String::from("display-1"),
            label: String::from("Monitor 1 (1920×1080)"),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            is_primary: true,
        });
    }

    out
}

unsafe extern "system" fn monitor_enum_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(data as *mut Vec<(i32, i32, i32, i32, bool)>) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
        let r = info.rcMonitor;
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);
        let primary = (info.dwFlags & MONITORINFOF_PRIMARY) != 0;
        list.push((r.left, r.top, w, h, primary));
    }
    1
}

struct WindowEnumCtx {
    exclude_hwnd: isize,
    items: Vec<WindowInfo>,
}

pub fn enumerate_windows(exclude_hwnd: isize) -> Vec<WindowInfo> {
    let mut ctx = WindowEnumCtx {
        exclude_hwnd,
        items: Vec::new(),
    };
    unsafe {
        EnumWindows(
            Some(window_enum_cb),
            &mut ctx as *mut WindowEnumCtx as LPARAM,
        );
    }
    ctx.items
        .sort_by(|a, b| a.process_name.to_lowercase().cmp(&b.process_name.to_lowercase()).then_with(|| a.title.cmp(&b.title)));
    ctx.items
}

unsafe extern "system" fn window_enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam as *mut WindowEnumCtx) };
    let raw_hwnd = hwnd as isize;
    if raw_hwnd == 0 || raw_hwnd == ctx.exclude_hwnd {
        return 1;
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW) != 0 {
            return 1;
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return 1;
        }
        let title_len = GetWindowTextLengthW(hwnd);
        if title_len <= 0 {
            return 1;
        }
        let mut buf = vec![0u16; (title_len + 1) as usize];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if copied <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize]).trim().to_string();
        if title.is_empty() || title == "Program Manager" || title == "Windows Input Experience" {
            return 1;
        }
        let Some(rect) = get_window_bounds(hwnd) else {
            return 1;
        };
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w < 100 || h < 80 {
            return 1;
        }
        let process_name = get_process_name_for_window(hwnd);
        ctx.items.push(WindowInfo {
            hwnd: raw_hwnd,
            title,
            process_name,
            width: w,
            height: h,
        });
    }
    1
}

unsafe fn get_window_bounds(hwnd: HWND) -> Option<RECT> {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut r as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr == 0 && (r.right - r.left) > 0 && (r.bottom - r.top) > 0 {
        return Some(r);
    }
    if unsafe { GetWindowRect(hwnd, &mut r) } != 0 && (r.right - r.left) > 0 && (r.bottom - r.top) > 0 {
        Some(r)
    } else {
        None
    }
}

unsafe fn get_process_name_for_window(hwnd: HWND) -> String {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return String::from("App");
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return String::from("App");
        }
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 || size == 0 {
            return String::from("App");
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        let fname = path.rsplit('\\').next().unwrap_or(&path);
        fname
            .strip_suffix(".exe")
            .or_else(|| fname.strip_suffix(".EXE"))
            .unwrap_or(fname)
            .to_string()
    }
}

struct DxgiSession {
    display_id: String,
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    last_bgra: Vec<u8>,
    has_frame: bool,
}

impl DxgiSession {
    fn open(display: &DisplayInfo) -> Option<Self> {
        if display.id == "all" {
            return None;
        }
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    output_idx += 1;
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    let r = desc.DesktopCoordinates;
                    let ow = r.right - r.left;
                    let oh = r.bottom - r.top;
                    if r.left != display.x || r.top != display.y || ow != display.width || oh != display.height {
                        continue;
                    }
                    let adapter_base: IDXGIAdapter = adapter.cast().ok()?;
                    let levels = [
                        D3D_FEATURE_LEVEL_11_0,
                        D3D_FEATURE_LEVEL_10_1,
                        D3D_FEATURE_LEVEL_10_0,
                    ];
                    let mut device: Option<ID3D11Device> = None;
                    let mut context: Option<ID3D11DeviceContext> = None;
                    D3D11CreateDevice(
                        Some(&adapter_base),
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .ok()?;
                    let device = device?;
                    let context = context?;
                    let output1: IDXGIOutput1 = output.cast().ok()?;
                    let dupl = output1.DuplicateOutput(&device).ok()?;

                    let tex_desc = D3D11_TEXTURE2D_DESC {
                        Width: ow as u32,
                        Height: oh as u32,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut staging: Option<ID3D11Texture2D> = None;
                    device
                        .CreateTexture2D(&tex_desc, None, Some(&mut staging))
                        .ok()?;
                    let staging = staging?;

                    return Some(Self {
                        display_id: display.id.clone(),
                        origin_x: r.left,
                        origin_y: r.top,
                        width: ow,
                        height: oh,
                        _device: device,
                        context,
                        dupl,
                        staging,
                        last_bgra: vec![0u8; (ow as usize) * (oh as usize) * 4],
                        has_frame: false,
                    });
                }
            }
        }
        None
    }

    fn acquire_bgra(&mut self, timeout_ms: u32) -> Result<bool, bool> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {
                    let copied = if let Some(res) = resource {
                        if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                            self.context.CopyResource(&self.staging, &tex);
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            if self
                                .context
                                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                                .is_ok()
                            {
                                let row_bytes = (self.width as usize) * 4;
                                let src_pitch = mapped.RowPitch as usize;
                                let src_ptr = mapped.pData as *const u8;
                                if src_pitch == row_bytes {
                                    ptr::copy_nonoverlapping(
                                        src_ptr,
                                        self.last_bgra.as_mut_ptr(),
                                        row_bytes * (self.height as usize),
                                    );
                                } else {
                                    for y in 0..(self.height as usize) {
                                        ptr::copy_nonoverlapping(
                                            src_ptr.add(y * src_pitch),
                                            self.last_bgra.as_mut_ptr().add(y * row_bytes),
                                            row_bytes,
                                        );
                                    }
                                }
                                self.context.Unmap(&self.staging, 0);
                                self.has_frame = true;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let _ = self.dupl.ReleaseFrame();
                    if copied || self.has_frame {
                        Ok(copied)
                    } else {
                        Err(false)
                    }
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if self.has_frame {
                        Ok(false)
                    } else {
                        Err(false)
                    }
                }
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => Err(true),
                Err(_) => Err(true),
            }
        }
    }
}

pub struct ScreenCapturer {
    dxgi: Option<DxgiSession>,
    dxgi_cooldown: u32,
    src_dc: HDC,
    src_dib: HBITMAP,
    src_bits: *mut u8,
    src_w: i32,
    src_h: i32,
    cur_dc: HDC,
    cur_dib: HBITMAP,
    cur_bits: *mut u8,
    rgb_buf: Vec<u8>,
}

unsafe impl Send for ScreenCapturer {}

impl ScreenCapturer {
    pub fn new() -> Self {
        Self {
            dxgi: None,
            dxgi_cooldown: 0,
            src_dc: ptr::null_mut(),
            src_dib: ptr::null_mut(),
            src_bits: ptr::null_mut(),
            src_w: 0,
            src_h: 0,
            cur_dc: ptr::null_mut(),
            cur_dib: ptr::null_mut(),
            cur_bits: ptr::null_mut(),
            rgb_buf: Vec::new(),
        }
    }

    pub fn capture_monitor_jpeg(
        &mut self,
        display: &DisplayInfo,
        preset: ResolutionPreset,
        quality: u8,
        include_cursor: bool,
    ) -> Option<(Vec<u8>, u32, u32, &'static str)> {
        if display.id != "all" {
            let need_reopen = match &self.dxgi {
                Some(s) => {
                    s.display_id != display.id
                        || s.width != display.width
                        || s.height != display.height
                        || s.origin_x != display.x
                        || s.origin_y != display.y
                }
                None => true,
            };
            if need_reopen {
                self.dxgi = None;
                if self.dxgi_cooldown == 0 {
                    self.dxgi = DxgiSession::open(display);
                    if self.dxgi.is_none() {
                        self.dxgi_cooldown = 45;
                    }
                } else {
                    self.dxgi_cooldown -= 1;
                }
            }

            if let Some(ref mut session) = self.dxgi {
                match session.acquire_bgra(16) {
                    Ok(_) => {
                        let src_w = session.width;
                        let src_h = session.height;
                        let ox = session.origin_x;
                        let oy = session.origin_y;
                        let (out_w, out_h) = compute_target_size(src_w, src_h, preset);
                        scale_bgra_to_rgb(&session.last_bgra, src_w, src_h, out_w, out_h, &mut self.rgb_buf);
                        if include_cursor {
                            self.overlay_cursor_on_rgb(ox, oy, src_w, src_h, out_w, out_h);
                        }
                        return encode_rgb_jpeg(&self.rgb_buf, out_w, out_h, quality)
                            .map(|j| (j, out_w as u32, out_h as u32, "DXGI"));
                    }
                    Err(fatal) => {
                        if fatal {
                            self.dxgi = None;
                            self.dxgi_cooldown = 20;
                        }
                    }
                }
            }
        } else {
            self.dxgi = None;
        }

        self.capture_monitor_gdi(display, preset, quality, include_cursor)
    }

    pub fn capture_window_jpeg(
        &mut self,
        hwnd_raw: isize,
        preset: ResolutionPreset,
        quality: u8,
        include_cursor: bool,
    ) -> Option<(Vec<u8>, u32, u32, &'static str)> {
        if hwnd_raw == 0 {
            return None;
        }
        let hwnd = hwnd_raw as HWND;
        unsafe {
            if IsWindow(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return None;
            }
            let rect = get_window_bounds(hwnd)?;
            let src_w = (rect.right - rect.left).max(16);
            let src_h = (rect.bottom - rect.top).max(16);
            let (out_w, out_h) = compute_target_size(src_w, src_h, preset);

            let screen_dc = GetDC(ptr::null_mut());
            if screen_dc.is_null() {
                return None;
            }
            if !self.ensure_source_surface(screen_dc, src_w, src_h) {
                ReleaseDC(ptr::null_mut(), screen_dc);
                return None;
            }

            let mut captured = PrintWindow(hwnd, self.src_dc, PW_RENDERFULLCONTENT) != 0;
            if !captured {
                captured = PrintWindow(hwnd, self.src_dc, 0) != 0;
            }
            if !captured {
                BitBlt(
                    self.src_dc,
                    0,
                    0,
                    src_w,
                    src_h,
                    screen_dc,
                    rect.left,
                    rect.top,
                    SRCCOPY,
                );
            }
            ReleaseDC(ptr::null_mut(), screen_dc);

            let bgra = std::slice::from_raw_parts(self.src_bits, (src_w as usize) * (src_h as usize) * 4);
            scale_bgra_to_rgb(bgra, src_w, src_h, out_w, out_h, &mut self.rgb_buf);
            if include_cursor {
                self.overlay_cursor_on_rgb(rect.left, rect.top, src_w, src_h, out_w, out_h);
            }
            encode_rgb_jpeg(&self.rgb_buf, out_w, out_h, quality)
                .map(|j| (j, out_w as u32, out_h as u32, "Window"))
        }
    }

    fn capture_monitor_gdi(
        &mut self,
        display: &DisplayInfo,
        preset: ResolutionPreset,
        quality: u8,
        include_cursor: bool,
    ) -> Option<(Vec<u8>, u32, u32, &'static str)> {
        let src_w = display.width.max(16);
        let src_h = display.height.max(16);
        let (out_w, out_h) = compute_target_size(src_w, src_h, preset);

        unsafe {
            let screen_dc = GetDC(ptr::null_mut());
            if screen_dc.is_null() {
                return None;
            }
            if !self.ensure_source_surface(screen_dc, src_w, src_h) {
                ReleaseDC(ptr::null_mut(), screen_dc);
                return None;
            }
            BitBlt(
                self.src_dc,
                0,
                0,
                src_w,
                src_h,
                screen_dc,
                display.x,
                display.y,
                SRCCOPY,
            );
            ReleaseDC(ptr::null_mut(), screen_dc);

            let bgra = std::slice::from_raw_parts(self.src_bits, (src_w as usize) * (src_h as usize) * 4);
            scale_bgra_to_rgb(bgra, src_w, src_h, out_w, out_h, &mut self.rgb_buf);
            if include_cursor {
                self.overlay_cursor_on_rgb(display.x, display.y, src_w, src_h, out_w, out_h);
            }
        }

        encode_rgb_jpeg(&self.rgb_buf, out_w, out_h, quality)
            .map(|j| (j, out_w as u32, out_h as u32, "GDI"))
    }

    fn overlay_cursor_on_rgb(
        &mut self,
        origin_x: i32,
        origin_y: i32,
        src_w: i32,
        src_h: i32,
        out_w: i32,
        out_h: i32,
    ) {
        unsafe {
            let mut ci: CURSORINFO = std::mem::zeroed();
            ci.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
            if GetCursorInfo(&mut ci) == 0
                || (ci.flags & CURSOR_SHOWING) == 0
                || ci.hCursor.is_null()
            {
                return;
            }
            let rel_x = ci.ptScreenPos.x - origin_x;
            let rel_y = ci.ptScreenPos.y - origin_y;
            if rel_x < -32 || rel_y < -32 || rel_x > src_w + 32 || rel_y > src_h + 32 {
                return;
            }

            let mut hot_x = 0i32;
            let mut hot_y = 0i32;
            let mut ii: ICONINFO = std::mem::zeroed();
            if GetIconInfo(ci.hCursor, &mut ii) != 0 {
                hot_x = ii.xHotspot as i32;
                hot_y = ii.yHotspot as i32;
                if !ii.hbmColor.is_null() {
                    DeleteObject(ii.hbmColor as *mut c_void);
                }
                if !ii.hbmMask.is_null() {
                    DeleteObject(ii.hbmMask as *mut c_void);
                }
            }

            let sx = out_w as f64 / src_w.max(1) as f64;
            let sy = out_h as f64 / src_h.max(1) as f64;
            let draw_x = ((rel_x - hot_x) as f64 * sx).round() as i32;
            let draw_y = ((rel_y - hot_y) as f64 * sy).round() as i32;

            if !self.ensure_cursor_surface() {
                return;
            }

            let patch = CURSOR_PATCH_SIZE;
            let patch_bits =
                std::slice::from_raw_parts_mut(self.cur_bits, (patch * patch * 4) as usize);

            for py in 0..patch {
                let ry = draw_y + py;
                for px in 0..patch {
                    let rx = draw_x + px;
                    let dst = ((py * patch + px) * 4) as usize;
                    if rx >= 0 && rx < out_w && ry >= 0 && ry < out_h {
                        let src = ((ry * out_w + rx) * 3) as usize;
                        patch_bits[dst] = self.rgb_buf[src + 2];
                        patch_bits[dst + 1] = self.rgb_buf[src + 1];
                        patch_bits[dst + 2] = self.rgb_buf[src];
                        patch_bits[dst + 3] = 255;
                    } else {
                        patch_bits[dst] = 0;
                        patch_bits[dst + 1] = 0;
                        patch_bits[dst + 2] = 0;
                        patch_bits[dst + 3] = 255;
                    }
                }
            }

            DrawIconEx(
                self.cur_dc,
                0,
                0,
                ci.hCursor,
                0,
                0,
                0,
                ptr::null_mut(),
                DI_NORMAL,
            );

            for py in 0..patch {
                let ry = draw_y + py;
                if ry < 0 || ry >= out_h {
                    continue;
                }
                for px in 0..patch {
                    let rx = draw_x + px;
                    if rx < 0 || rx >= out_w {
                        continue;
                    }
                    let src = ((py * patch + px) * 4) as usize;
                    let dst = ((ry * out_w + rx) * 3) as usize;
                    self.rgb_buf[dst] = patch_bits[src + 2];
                    self.rgb_buf[dst + 1] = patch_bits[src + 1];
                    self.rgb_buf[dst + 2] = patch_bits[src];
                }
            }
        }
    }

    unsafe fn ensure_source_surface(&mut self, screen_dc: HDC, w: i32, h: i32) -> bool {
        if !self.src_dc.is_null() && !self.src_dib.is_null() && self.src_w == w && self.src_h == h {
            return true;
        }
        unsafe {
            if !self.src_dib.is_null() {
                DeleteObject(self.src_dib as *mut c_void);
                self.src_dib = ptr::null_mut();
            }
            if !self.src_dc.is_null() {
                DeleteDC(self.src_dc);
                self.src_dc = ptr::null_mut();
            }
            let dc = CreateCompatibleDC(screen_dc);
            if dc.is_null() {
                return false;
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let hbmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            if hbmp.is_null() || bits.is_null() {
                DeleteDC(dc);
                return false;
            }
            SelectObject(dc, hbmp as *mut c_void);
            self.src_dc = dc;
            self.src_dib = hbmp;
            self.src_bits = bits as *mut u8;
            self.src_w = w;
            self.src_h = h;
            true
        }
    }

    unsafe fn ensure_cursor_surface(&mut self) -> bool {
        if !self.cur_dc.is_null() && !self.cur_dib.is_null() {
            return true;
        }
        unsafe {
            let screen_dc = GetDC(ptr::null_mut());
            if screen_dc.is_null() {
                return false;
            }
            let dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            if dc.is_null() {
                return false;
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: CURSOR_PATCH_SIZE,
                biHeight: -CURSOR_PATCH_SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let hbmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            if hbmp.is_null() || bits.is_null() {
                DeleteDC(dc);
                return false;
            }
            SelectObject(dc, hbmp as *mut c_void);
            self.cur_dc = dc;
            self.cur_dib = hbmp;
            self.cur_bits = bits as *mut u8;
            true
        }
    }
}

impl Drop for ScreenCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.src_dib.is_null() {
                DeleteObject(self.src_dib as *mut c_void);
            }
            if !self.src_dc.is_null() {
                DeleteDC(self.src_dc);
            }
            if !self.cur_dib.is_null() {
                DeleteObject(self.cur_dib as *mut c_void);
            }
            if !self.cur_dc.is_null() {
                DeleteDC(self.cur_dc);
            }
        }
    }
}

fn scale_bgra_to_rgb(
    bgra: &[u8],
    src_w: i32,
    src_h: i32,
    out_w: i32,
    out_h: i32,
    rgb_buf: &mut Vec<u8>,
) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;
    rgb_buf.resize(ow * oh * 3, 0);

    if sw == ow && sh == oh {
        for (dst, px) in rgb_buf.chunks_exact_mut(3).zip(bgra.chunks_exact(4)) {
            dst[0] = px[2];
            dst[1] = px[1];
            dst[2] = px[0];
        }
        return;
    }

    let mut x_map = Vec::with_capacity(ow);
    for x in 0..ow {
        x_map.push(((x * sw) / ow) * 4);
    }

    let src_row_bytes = sw * 4;
    let dst_row_bytes = ow * 3;
    for y in 0..oh {
        let sy = (y * sh) / oh;
        let src_row = &bgra[sy * src_row_bytes..(sy + 1) * src_row_bytes];
        let dst_row = &mut rgb_buf[y * dst_row_bytes..(y + 1) * dst_row_bytes];
        for (x, &sx_off) in x_map.iter().enumerate() {
            let d = x * 3;
            dst_row[d] = src_row[sx_off + 2];
            dst_row[d + 1] = src_row[sx_off + 1];
            dst_row[d + 2] = src_row[sx_off];
        }
    }
}

fn encode_rgb_jpeg(rgb: &[u8], out_w: i32, out_h: i32, quality: u8) -> Option<Vec<u8>> {
    let mut jpeg_out = Vec::with_capacity(64 * 1024);
    let encoder = Encoder::new(&mut jpeg_out, quality.clamp(25, 95));
    encoder
        .encode(rgb, out_w as u16, out_h as u16, ColorType::Rgb)
        .ok()?;
    Some(jpeg_out)
}

pub fn make_privacy_frame_jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
    for y in 0..(h as usize) {
        for x in 0..(w as usize) {
            let idx = (y * (w as usize) + x) * 3;
            let stripe = ((x + y) / 28) % 2 == 0;
            rgb[idx] = if stripe { 15 } else { 19 };
            rgb[idx + 1] = if stripe { 19 } else { 25 };
            rgb[idx + 2] = if stripe { 27 } else { 36 };
        }
    }
    let mut out = Vec::new();
    let enc = Encoder::new(&mut out, 65);
    let _ = enc.encode(&rgb, w, h, ColorType::Rgb);
    out
}

pub fn compute_target_size(src_w: i32, src_h: i32, preset: ResolutionPreset) -> (i32, i32) {
    let Some(max_h) = preset.max_height() else {
        return (even_dim(src_w), even_dim(src_h));
    };
    if src_h <= max_h {
        return (even_dim(src_w), even_dim(src_h));
    }
    let scale = max_h as f64 / src_h as f64;
    let out_w = ((src_w as f64) * scale).round() as i32;
    (even_dim(out_w.max(64)), even_dim(max_h.max(64)))
}

fn even_dim(v: i32) -> i32 {
    let clamped = v.max(16);
    clamped - (clamped % 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_scaled_even_dimensions() {
        assert_eq!(compute_target_size(2560, 1440, ResolutionPreset::P1080), (1920, 1080));
        assert_eq!(compute_target_size(2560, 1440, ResolutionPreset::P720), (1280, 720));
        assert_eq!(compute_target_size(1920, 1080, ResolutionPreset::P1080), (1920, 1080));
        assert_eq!(compute_target_size(1366, 768, ResolutionPreset::Native), (1366, 768));
    }

    #[test]
    fn encodes_privacy_frame_as_valid_jpeg() {
        let bytes = make_privacy_frame_jpeg(320, 180);
        assert!(bytes.len() > 200);
        assert_eq!(&bytes[0..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn scales_bgra_pixels_to_rgb_cleanly() {
        let bgra = vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ];
        let mut rgb = Vec::new();
        scale_bgra_to_rgb(&bgra, 2, 2, 2, 2, &mut rgb);
        assert_eq!(rgb, vec![30, 20, 10, 60, 50, 40, 90, 80, 70, 120, 110, 100]);
    }
}
