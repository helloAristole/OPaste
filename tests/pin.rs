#[path = "../src/pin.rs"]
mod pin;

use opaste::{Bitmap, Clip};
use std::sync::atomic::AtomicBool;
use windows_sys::Win32::Foundation::{POINT, RECT};

#[test]
fn long_image_can_zoom_past_the_screen_and_stay_in_range() {
    let scaled = pin::scaled_extent((400, 4000), 2.0);
    assert_eq!(scaled, (800, 8000));
    assert_eq!(pin::clamp_pan((-20, 9000), scaled, (800, 600)), (0, 7400));
}

#[test]
fn fit_preserves_aspect_ratio_and_never_rounds_to_zero() {
    let fit = |size| pin::zoom_size(size, 1.0, (800, 600));
    assert_eq!(fit((4000, 2000)), (800, 400));
    assert_eq!(fit((800, 1600)), (300, 600));
    assert_eq!(fit((100, 50)), (100, 50));
    assert_eq!(fit((1, 100_000)), (1, 600));
}

#[test]
fn zoom_is_reversible_and_stays_inside_work_area() {
    let base = (400, 200);
    let limit = (960, 700);
    assert_eq!(pin::zoom_size(base, 1.2, limit), (480, 240));
    let enlarged = pin::zoom_size(base, 1.2, limit);
    assert_eq!(pin::zoom_size(enlarged, 1.0 / 1.2, limit), base);
    assert_eq!(pin::zoom_size(base, 12.0, limit), (960, 480));
    assert_eq!(pin::zoom_size(base, 0.0, limit), (1, 1));
}

#[test]
fn placement_handles_negative_monitors_and_taskbar() {
    let work = RECT {
        left: -1920,
        top: -100,
        right: 0,
        bottom: 940,
    };
    let rect = pin::place(POINT { x: -40, y: 900 }, (640, 480), work);
    assert_eq!(
        (rect.left, rect.top, rect.right, rect.bottom),
        (-640, 460, 0, 940)
    );
    let rect = pin::place(POINT { x: -2100, y: -150 }, (2200, 1700), work);
    assert_eq!(
        (rect.left, rect.top, rect.right, rect.bottom),
        (-1920, -100, 0, 940)
    );
}

#[test]
fn broken_images_are_rejected_before_any_window_is_created() {
    for (width, height) in [(0, 2), (3, 3), (u32::MAX, u32::MAX)] {
        let image = Bitmap {
            width,
            height,
            pixels: vec![],
        };
        assert!(pin::show(Clip::Image(image), true).is_err());
    }
}

#[test]
fn preview_averages_pixels_and_can_recover_the_original_bgra() {
    let image = Bitmap {
        width: 2,
        height: 2,
        pixels: vec![
            0, 10, 20, 255, 20, 30, 40, 255, 40, 50, 60, 255, 60, 70, 80, 255,
        ],
    };
    let cancel = AtomicBool::new(false);
    let png = pin::encode(&image, &cancel).unwrap();
    let small = pin::preview(&png, (1, 1), &cancel).unwrap();
    assert_eq!(small.pixels, [30, 40, 50, 255]);
    assert_eq!(pin::preview(&png, (2, 2), &cancel).unwrap(), image);
}

#[test]
fn cancelled_work_and_invalid_png_do_not_produce_partial_previews() {
    let image = Bitmap {
        width: 1,
        height: 1,
        pixels: vec![5, 10, 15, 255],
    };
    let cancel = AtomicBool::new(true);
    assert!(pin::encode(&image, &cancel).is_none());
    let png = pin::encode(&image, &AtomicBool::new(false)).unwrap();
    assert!(pin::preview(&png, (1, 1), &cancel).is_none());
    assert!(pin::preview(&[1, 2, 3], (1, 1), &AtomicBool::new(false)).is_none());
}

#[test]
fn odd_dimensions_include_the_last_pixel_and_reject_incomplete_png() {
    let image = Bitmap {
        width: 5,
        height: 3,
        pixels: (0..15).flat_map(|n| [n, 0, 0, 255]).collect(),
    };
    let cancel = AtomicBool::new(false);
    let png = pin::encode(&image, &cancel).unwrap();
    let small = pin::preview(&png, (2, 2), &cancel).unwrap();
    assert_eq!(
        small.pixels,
        [0, 0, 0, 255, 3, 0, 0, 255, 8, 0, 0, 255, 10, 0, 0, 255]
    );
    assert!(pin::preview(&png[..png.len() - 12], (2, 2), &cancel).is_none());
}

#[test]
fn large_flat_image_keeps_only_a_small_preview_and_compressed_pixels() {
    let image = Bitmap {
        width: 1920,
        height: 1080,
        pixels: vec![255; 1920 * 1080 * 4],
    };
    let cancel = AtomicBool::new(false);
    let png = pin::encode(&image, &cancel).unwrap();
    let small = pin::preview(&png, (320, 180), &cancel).unwrap();
    assert_eq!(small.pixels.len(), 320 * 180 * 4);
    assert!(small.pixels.capacity() + png.capacity() < image.pixels.len() / 10);
}
