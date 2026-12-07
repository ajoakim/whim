//! The native window/taskbar icon.
//!
//! The source artwork and generated platform assets live in `assets/icons/`.
//! Embedding raw RGBA avoids pulling an image decoder into the binary just to
//! show a 128 px icon; at 64 KiB it is a small, fixed cost.

use eframe::egui::IconData;

pub const WINDOW_ICON_SIZE: u32 = 128;

const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../assets/icons/whim-128.rgba");

/// Returns the icon handed to the windowing system by eframe.
pub fn window_icon() -> IconData {
    let expected = (WINDOW_ICON_SIZE * WINDOW_ICON_SIZE * 4) as usize;
    assert_eq!(
        WINDOW_ICON_RGBA.len(),
        expected,
        "embedded icon has the wrong size"
    );
    IconData {
        rgba: WINDOW_ICON_RGBA.to_vec(),
        width: WINDOW_ICON_SIZE,
        height: WINDOW_ICON_SIZE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS_ICON: &[u8] = include_bytes!("../assets/icons/whim.ico");

    #[test]
    fn embedded_window_icon_is_valid_rgba() {
        let icon = window_icon();
        assert_eq!(icon.width, WINDOW_ICON_SIZE);
        assert_eq!(icon.height, WINDOW_ICON_SIZE);
        assert_eq!(
            icon.rgba.len(),
            (WINDOW_ICON_SIZE * WINDOW_ICON_SIZE * 4) as usize
        );

        assert!(
            icon.rgba
                .iter()
                .skip(3)
                .step_by(4)
                .any(|&alpha| alpha == 255),
            "icon is fully transparent"
        );
        assert_eq!(
            &icon.rgba[..4],
            &[0, 0, 0, 0],
            "rounded corner should be transparent"
        );
    }

    #[test]
    fn windows_icon_asset_has_expected_sizes() {
        assert_eq!(&WINDOWS_ICON[..4], &[0, 0, 1, 0]);
        let count = u16::from_le_bytes(WINDOWS_ICON[4..6].try_into().unwrap());
        assert_eq!(count, 7);

        let mut sizes = Vec::new();
        let (entries, _) = WINDOWS_ICON[6..].as_chunks::<16>();
        assert!(entries.len() >= count as usize);
        for entry in entries.iter().take(count as usize) {
            let width = if entry[0] == 0 { 256 } else { entry[0] as u16 };
            let height = if entry[1] == 0 { 256 } else { entry[1] as u16 };
            assert_eq!(width, height);
            sizes.push(width);

            let bytes = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            assert!(bytes > 0);
            assert!(
                offset
                    .checked_add(bytes)
                    .is_some_and(|end| end <= WINDOWS_ICON.len())
            );
        }
        assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 256]);
    }
}
