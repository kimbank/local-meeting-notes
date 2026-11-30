use block2::RcBlock;
use objc2::{runtime::Bool, AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSBezierPath, NSColor, NSImage, NSLineCapStyle};
use objc2_foundation::{NSData, NSPoint, NSRect, NSSize};
use tauri::AppHandle;

pub fn set(app: &AppHandle, color: Option<&str>) -> Result<(), String> {
    let color = color.map(parse_hex_color).transpose()?;
    app.run_on_main_thread(move || {
        let Some(main_thread) = MainThreadMarker::new() else {
            return;
        };
        let application = NSApplication::sharedApplication(main_thread);
        let icon = match color {
            Some(rgb) => Some(themed_icon(rgb)),
            None => NSImage::initWithData(
                NSImage::alloc(),
                &NSData::with_bytes(include_bytes!("../icons/icon.png")),
            ),
        };
        // AppKit updates the running app's Dock icon on the main thread.
        unsafe { application.setApplicationIconImage(icon.as_deref()) };
    })
    .map_err(|error| error.to_string())
}

fn parse_hex_color(color: &str) -> Result<[f64; 3], String> {
    let hex = color
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("유효하지 않은 Dock 아이콘 색상입니다.")?;
    Ok([0, 2, 4].map(|offset| {
        f64::from(u8::from_str_radix(&hex[offset..offset + 2], 16).expect("validated hex")) / 255.0
    }))
}

fn themed_icon(rgb: [f64; 3]) -> objc2::rc::Retained<NSImage> {
    let size = NSSize::new(512.0, 512.0);
    let draw = RcBlock::new(move |_: NSRect| {
        draw_icon(size, rgb);
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(size, false, &draw)
}

fn draw_icon(size: NSSize, rgb: [f64; 3]) {
    // Match the transparent padding and artwork scale in icons/mark.svg.
    const ARTWORK_SCALE: f64 = 0.8125;
    let center = size.width / 2.0;
    let margin = center * (1.0 - ARTWORK_SCALE);
    let artwork_size = NSSize::new(size.width * ARTWORK_SCALE, size.height * ARTWORK_SCALE);
    let bounds = NSRect::new(NSPoint::new(margin, margin), artwork_size);
    let radius = 108.0 * ARTWORK_SCALE;
    let background =
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
    let waveform = NSBezierPath::bezierPath();
    waveform.setLineCapStyle(NSLineCapStyle::Round);
    waveform.setLineWidth(26.0 * ARTWORK_SCALE);
    for (x, half_height) in [
        (128.0, 27.0),
        (192.0, 72.0),
        (256.0, 117.0),
        (320.0, 72.0),
        (384.0, 27.0),
    ] {
        let x = margin + x * ARTWORK_SCALE;
        let half_height = half_height * ARTWORK_SCALE;
        waveform.moveToPoint(NSPoint::new(x, center - half_height));
        waveform.lineToPoint(NSPoint::new(x, center + half_height));
    }

    tint(rgb, 0.96).setFill();
    background.fill();
    tint(rgb, 0.28).setStroke();
    waveform.stroke();
}

fn tint(rgb: [f64; 3], white_fraction: f64) -> objc2::rc::Retained<NSColor> {
    let [red, green, blue] = rgb.map(|channel| channel + (1.0 - channel) * white_fraction);
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, 1.0)
}
