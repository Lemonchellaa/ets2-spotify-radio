//! Иконка приложения: круг с «волнами» радио. Рисуется кодом, без файлов-ресурсов.

/// RGBA (не премультиплицированный), size×size. on_air — зелёный круг с тёмными волнами.
pub fn app_icon_rgba(size: u32, on_air: bool) -> Vec<u8> {
    let s = size as f32;
    let c = s / 2.0;
    let bg: [f32; 3] = if on_air { [30.0, 215.0, 96.0] } else { [40.0, 40.0, 40.0] };
    let fg: [f32; 3] = if on_air { [10.0, 10.0, 10.0] } else { [30.0, 215.0, 96.0] };
    let thick = s * 0.075;
    let dot = s * 0.08;
    let radii = [s * 0.2, s * 0.32];
    // концы дуг: ±45° и 135°/225°
    let ends: Vec<(f32, f32)> = radii
        .iter()
        .flat_map(|r| [45f32, -45.0, 135.0, 225.0].map(|a| (c + r * a.to_radians().cos(), c + r * a.to_radians().sin())))
        .collect();

    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (dx, dy) = (px - c, py - c);
            let d = (dx * dx + dy * dy).sqrt();
            let bg_cov = (c - 1.0 - d + 0.5).clamp(0.0, 1.0);
            if bg_cov <= 0.0 {
                continue;
            }
            let mut fg_cov = (dot - d + 0.5).clamp(0.0, 1.0);
            let ang = dy.atan2(dx).to_degrees(); // -180..180
            let in_arc = ang.abs() <= 45.0 || ang.abs() >= 135.0;
            for r in radii {
                if in_arc {
                    fg_cov = fg_cov.max((thick / 2.0 - (d - r).abs() + 0.5).clamp(0.0, 1.0));
                }
            }
            for (ex, ey) in &ends {
                let de = ((px - ex).powi(2) + (py - ey).powi(2)).sqrt();
                fg_cov = fg_cov.max((thick / 2.0 - de + 0.5).clamp(0.0, 1.0));
            }
            let i = ((y * size + x) * 4) as usize;
            for k in 0..3 {
                out[i + k] = (bg[k] + (fg[k] - bg[k]) * fg_cov).round() as u8;
            }
            out[i + 3] = (bg_cov * 255.0).round() as u8;
        }
    }
    out
}

/// HICON для трея.
pub fn hicon(size: u32, on_air: bool) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::UI::WindowsAndMessaging::CreateIcon;
    let rgba = app_icon_rgba(size, on_air);
    let mut bgra = rgba.clone();
    for p in bgra.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    let and_mask = vec![0u8; (size * size / 8) as usize];
    unsafe { CreateIcon(None, size as i32, size as i32, 1, 32, and_mask.as_ptr(), bgra.as_ptr()).unwrap_or_default() }
}
