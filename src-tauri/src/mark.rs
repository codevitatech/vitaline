//! The tray icon's picture: the Vitaline V, drawn at runtime, so that no PNG
//! per platform, theme and state has to be shipped.
//!
//! Everything here is pure and compiles on every platform; reading which colour
//! the bar wants is `tray.rs`'s job.

/// Width and height of the square image. macOS scales a status item image to
/// 18 pt high, so 36 px is its 2x size; Windows shows 16 px at 100% scale and
/// downscales 32 px cleanly.
pub const ICON_SIZE: usize = if cfg!(target_os = "macos") { 36 } else { 32 };

/// Space above and below the V, in pixels. macOS gets more, so the V sits at
/// the optical size of the neighbouring menu bar icons.
pub const ICON_MARGIN: usize = if cfg!(target_os = "macos") { 2 } else { 1 };

/// The app's failed red (`--bad` in `styles.css`).
pub const BADGE_RED: [u8; 3] = [248, 81, 73];

const BLACK: [u8; 3] = [0, 0, 0];
const WHITE: [u8; 3] = [255, 255, 255];

/// The `viewBox` of `assets/brand/vitaline-icon-black.svg`.
const VIEW_WIDTH: f32 = 281.0;
const VIEW_HEIGHT: f32 = 303.0;

/// The start point of the brand path, then its cubic Bezier segments (two
/// control points and an end point each), copied from the SVG unchanged.
const START: [f32; 2] = [131.29, 172.25];
#[rustfmt::skip]
const CURVES: [[f32; 6]; 10] = [
    [114.23, 145.16, 84.52, 82.59, 61.13, 44.98],
    [55.55, 38.99, 48.04, 35.12, 41.29, 30.67],
    [29.85, 23.71, 18.20, 16.61, 5.93, 11.10],
    [2.05, 9.12, 0.00, 7.87, 1.47, 10.17],
    [59.14, 99.67, 90.21, 216.47, 138.33, 303.00],
    [163.48, 272.30, 257.99, 49.08, 277.86, 6.78],
    [280.95, 0.40, 274.27, 0.53, 269.54, 0.66],
    [253.42, 0.87, 236.13, 0.00, 220.13, 1.06],
    [194.15, 29.07, 159.28, 126.72, 131.30, 172.25],
    // The closing `Z`, as a straight segment.
    [131.30, 172.25, 131.29, 172.25, 131.29, 172.25],
];

/// Straight segments per curve: far below a pixel of error at icon sizes.
const STEPS: usize = 24;
/// Samples per pixel along each axis, for anti-aliasing.
const SAMPLES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code, reason = "a build constructs only its own platform")]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
}

/// The V takes the bar's own foreground colour. `dark_bar` is ignored on
/// Linux, where panels are dark as a rule and the theme is not readable.
pub fn v_colour(platform: Platform, dark_bar: bool) -> [u8; 3] {
    match platform {
        Platform::Linux => WHITE,
        Platform::MacOs | Platform::Windows if dark_bar => WHITE,
        Platform::MacOs | Platform::Windows => BLACK,
    }
}

/// Reads the registry's `SystemUsesLightTheme`: 0 is a dark taskbar. A missing
/// value means Windows never left its default, which is dark.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn taskbar_is_dark(system_uses_light_theme: Option<u32>) -> bool {
    system_uses_light_theme.unwrap_or(0) == 0
}

/// Draws the V in `colour` as straight-alpha RGBA, `size` x `size` pixels.
/// With `badge`, a red dot a third of the icon wide sits at the bottom right,
/// separated from the V by a transparent ring.
pub fn render(size: usize, margin: usize, colour: [u8; 3], badge: bool) -> Vec<u8> {
    let outline = outline();
    let scale = (size - 2 * margin) as f32 / VIEW_HEIGHT;
    let left = (size as f32 - VIEW_WIDTH * scale) / 2.0;
    let top = margin as f32;

    let radius = size as f32 / 6.0;
    // Level with the V's tip, and far enough in to overlap its right arm.
    let centre = (size - margin) as f32 - radius;
    let cut_radius = radius + size as f32 / 16.0;

    let mut buffer = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let (mut in_v, mut in_badge) = (0, 0);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    let from_badge = (px - centre).hypot(py - centre);
                    if badge && from_badge <= radius {
                        in_badge += 1;
                    } else if badge && from_badge <= cut_radius {
                        // The cut-out ring stays empty.
                    } else if contains(&outline, (px - left) / scale, (py - top) / scale) {
                        in_v += 1;
                    }
                }
            }

            let covered = in_v + in_badge;
            if covered == 0 {
                continue;
            }
            let i = (y * size + x) * 4;
            for channel in 0..3 {
                let sum = in_v * colour[channel] as usize + in_badge * BADGE_RED[channel] as usize;
                buffer[i + channel] = ((sum + covered / 2) / covered) as u8;
            }
            buffer[i + 3] = ((covered * 255) as f32 / (SAMPLES * SAMPLES) as f32).round() as u8;
        }
    }
    buffer
}

/// The brand path flattened to a polygon, in `viewBox` units.
fn outline() -> Vec<[f32; 2]> {
    let mut points = vec![START];
    let mut from = START;
    for [ax, ay, bx, by, x, y] in CURVES {
        for step in 1..=STEPS {
            let t = step as f32 / STEPS as f32;
            let u = 1.0 - t;
            let (c0, c1, c2, c3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            points.push([
                c0 * from[0] + c1 * ax + c2 * bx + c3 * x,
                c0 * from[1] + c1 * ay + c2 * by + c3 * y,
            ]);
        }
        from = [x, y];
    }
    points
}

/// Even-odd point-in-polygon test, the SVG's `fill-rule`.
fn contains(polygon: &[[f32; 2]], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut previous = polygon[polygon.len() - 1];
    for &point in polygon {
        if (point[1] > y) != (previous[1] > y) {
            let t = (y - point[1]) / (previous[1] - point[1]);
            if x < point[0] + t * (previous[0] - point[0]) {
                inside = !inside;
            }
        }
        previous = point;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (size, margin) of macOS and of Windows and Linux.
    const SIZES: [(usize, usize); 2] = [(36, 2), (32, 1)];

    fn pixel(buffer: &[u8], size: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * size + x) * 4;
        [buffer[i], buffer[i + 1], buffer[i + 2], buffer[i + 3]]
    }

    fn is_red(p: [u8; 4]) -> bool {
        p[3] > 0 && p[..3] == BADGE_RED
    }

    #[test]
    fn outline_is_the_brand_svg_path() {
        let svg = include_str!("../../assets/brand/vitaline-icon-black.svg");
        let d = svg
            .split(" d=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let from_svg: Vec<f32> = d
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .filter(|n| !n.is_empty())
            .map(|n| n.parse().unwrap())
            .collect();
        let mut ours = START.to_vec();
        ours.extend(CURVES[..CURVES.len() - 1].iter().flatten());
        assert_eq!(ours, from_svg);
    }

    #[test]
    fn v_covers_the_expected_area_inside_its_margin() {
        for (size, margin) in SIZES {
            let icon = render(size, margin, WHITE, false);
            assert_eq!(icon.len(), size * size * 4);

            let covered: f32 = icon.chunks(4).map(|p| p[3] as f32 / 255.0).sum();
            let share = covered / (size * size) as f32;
            assert!((0.18..0.30).contains(&share), "{size}: {share}");

            for y in 0..size {
                for x in 0..size {
                    if y < margin || y >= size - margin || x < margin || x >= size - margin {
                        assert_eq!(pixel(&icon, size, x, y)[3], 0, "{size}: {x},{y}");
                    }
                }
            }
            // A V: open between the arms at the top, filled towards the tip.
            assert_eq!(pixel(&icon, size, size / 2, size / 5)[3], 0);
            assert_eq!(pixel(&icon, size, size / 2, size * 3 / 4)[3], 255);
        }
    }

    #[test]
    fn badge_is_red_only_when_failed() {
        for (size, margin) in SIZES {
            for colour in [BLACK, WHITE] {
                let plain = render(size, margin, colour, false);
                let failed = render(size, margin, colour, true);
                let at = size - margin - size / 6 - 1;

                assert!(plain.chunks(4).all(|p| p[3] == 0 || p[..3] == colour));
                assert_eq!(pixel(&failed, size, at, at), [248, 81, 73, 255]);

                let red: Vec<usize> = (0..size * size)
                    .filter(|i| is_red(pixel(&failed, size, i % size, i / size)))
                    .collect();
                let width = red.iter().map(|i| i % size).max().unwrap()
                    - red.iter().map(|i| i % size).min().unwrap()
                    + 1;
                assert!(width.abs_diff(size / 3) <= 2, "{size}: {width}");
                assert!(red
                    .iter()
                    .all(|i| i % size > size / 2 && i / size > size / 2));
            }
        }
    }

    #[test]
    fn cut_out_ring_is_transparent() {
        for (size, margin) in SIZES {
            let plain = render(size, margin, WHITE, false);
            let failed = render(size, margin, WHITE, true);
            let radius = size as f32 / 6.0;
            let centre = (size - margin) as f32 - radius;
            let ring = radius + size as f32 / 32.0;

            let mut cut_from_v = 0;
            // All around the middle of the ring.
            for degrees in 0..360 {
                let angle = (degrees as f32).to_radians();
                let x = (centre + ring * angle.cos()).floor() as usize;
                let y = (centre + ring * angle.sin()).floor() as usize;
                if x >= size || y >= size {
                    continue;
                }
                let p = pixel(&failed, size, x, y);
                // A sampled pixel may straddle an edge of the ring; none of it
                // is the V's solid colour.
                assert!(p[3] < 128, "{size}: {x},{y} {p:?}");
                if pixel(&plain, size, x, y)[3] == 255 {
                    cut_from_v += 1;
                }
            }
            assert!(cut_from_v > 0, "{size}: the ring never crosses the V");
        }
    }

    #[test]
    fn v_colour_follows_the_bar() {
        let cases = [
            (Platform::Windows, taskbar_is_dark(Some(0)), WHITE),
            (Platform::Windows, taskbar_is_dark(Some(1)), BLACK),
            (Platform::Windows, taskbar_is_dark(None), WHITE),
            (Platform::MacOs, true, WHITE),
            (Platform::MacOs, false, BLACK),
            (Platform::Linux, true, WHITE),
            (Platform::Linux, false, WHITE),
        ];
        for (platform, dark, expected) in cases {
            assert_eq!(v_colour(platform, dark), expected, "{platform:?} {dark}");
        }
    }
}
