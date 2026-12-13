// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    DEFAULT_AVATAR_SIZE, DesktopWorkArea, MAX_AVATAR_SIZE, MIN_AVATAR_SIZE, PET_BUBBLE_HEIGHT_PT,
    PET_BUBBLE_WIDTH_PT, PET_TRAY_HEIGHT_PT, PET_TRAY_WIDTH_PT, PetBodyRect, PetDockSide,
    PetOverlayAlign, PetSatellitePlacement, PetTrayPlacement, pet_tight_size_pt,
};

fn assert_pt_eq(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn pet_satellite_geometry_locks_anchor_and_flips_tray() {
    assert_eq!(pet_tight_size_pt(DEFAULT_AVATAR_SIZE), (140, 136));
    assert_eq!(
        pet_tight_size_pt(0),
        (MIN_AVATAR_SIZE + 32, MIN_AVATAR_SIZE + 28)
    );
    assert_eq!(
        pet_tight_size_pt(400),
        (MAX_AVATAR_SIZE + 32, MAX_AVATAR_SIZE + 28)
    );

    let area = DesktopWorkArea {
        left: 0.0,
        top: 25.0,
        right: 1440.0,
        bottom: 900.0,
    };
    let (tight_w, tight_h) = pet_tight_size_pt(DEFAULT_AVATAR_SIZE);

    let center_pet = PetBodyRect {
        x: 650.0,
        y: 500.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let center_tray = PetSatellitePlacement::compute_tray(center_pet, area, PetDockSide::None);
    assert_eq!(center_tray.placement, PetTrayPlacement::Below);
    assert_eq!(center_tray.align, PetOverlayAlign::Center);
    assert_pt_eq(center_tray.x, 564.0);
    assert_pt_eq(center_tray.y, 636.0);
    assert_eq!(center_tray.anchor_x_pt, PET_TRAY_WIDTH_PT / 2);

    let center_bubble = PetSatellitePlacement::compute_bubble(center_pet, area, PetDockSide::None);
    assert_eq!(center_bubble.align, PetOverlayAlign::Center);
    assert_pt_eq(center_bubble.x, 546.0);
    assert_pt_eq(center_bubble.y, 500.0 - f64::from(PET_BUBBLE_HEIGHT_PT));
    assert_eq!(center_bubble.anchor_x_pt, PET_BUBBLE_WIDTH_PT / 2);

    let right_pet = PetBodyRect {
        x: area.right - f64::from(tight_w),
        y: 420.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let right_tray = PetSatellitePlacement::compute_tray(right_pet, area, PetDockSide::Right);
    assert_pt_eq(right_tray.x, area.right - f64::from(PET_TRAY_WIDTH_PT));
    assert_eq!(right_tray.align, PetOverlayAlign::Right);
    assert_eq!(right_tray.anchor_x_pt, PET_TRAY_WIDTH_PT - tight_w / 2);
    assert_eq!(right_tray.placement, PetTrayPlacement::Below);

    let right_bubble = PetSatellitePlacement::compute_bubble(right_pet, area, PetDockSide::Right);
    assert_pt_eq(right_bubble.x, area.right - f64::from(PET_BUBBLE_WIDTH_PT));
    assert_eq!(right_bubble.align, PetOverlayAlign::Right);
    assert_eq!(right_bubble.anchor_x_pt, PET_BUBBLE_WIDTH_PT - tight_w / 2);

    let left_pet = PetBodyRect {
        x: area.left,
        y: 420.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let left_tray = PetSatellitePlacement::compute_tray(left_pet, area, PetDockSide::Left);
    assert_pt_eq(left_tray.x, area.left);
    assert_eq!(left_tray.align, PetOverlayAlign::Left);
    assert_eq!(left_tray.anchor_x_pt, tight_w / 2);

    let bottom_pet = PetBodyRect {
        x: 650.0,
        y: area.bottom - f64::from(tight_h) - 20.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let flipped_tray = PetSatellitePlacement::compute_tray(bottom_pet, area, PetDockSide::None);
    assert_eq!(flipped_tray.placement, PetTrayPlacement::Above);
    assert_pt_eq(flipped_tray.y, bottom_pet.y - f64::from(PET_TRAY_HEIGHT_PT));
}

#[test]
fn pet_satellite_geometry_stays_clamped_across_sizes_and_edges() {
    let area = DesktopWorkArea {
        left: 0.0,
        top: 25.0,
        right: 1440.0,
        bottom: 900.0,
    };
    for size in [0_u16, 72, 108, 160, 400] {
        let (w, h) = pet_tight_size_pt(size);
        for x in [
            area.left,
            10.0,
            700.0,
            area.right - f64::from(w) - 10.0,
            area.right - f64::from(w),
        ] {
            for y in [area.top, 400.0, area.bottom - f64::from(h)] {
                let rect = PetBodyRect {
                    x,
                    y,
                    width: f64::from(w),
                    height: f64::from(h),
                };
                for side in [PetDockSide::None, PetDockSide::Left, PetDockSide::Right] {
                    let tray = PetSatellitePlacement::compute_tray(rect, area, side);
                    assert!(
                        tray.x >= area.left && tray.x + f64::from(PET_TRAY_WIDTH_PT) <= area.right
                    );
                    assert!(
                        tray.y >= area.top && tray.y + f64::from(PET_TRAY_HEIGHT_PT) <= area.bottom
                    );
                    assert!(tray.anchor_x_pt >= 16 && tray.anchor_x_pt <= PET_TRAY_WIDTH_PT - 16);

                    let bubble = PetSatellitePlacement::compute_bubble(rect, area, side);
                    assert!(
                        bubble.x >= area.left
                            && bubble.x + f64::from(PET_BUBBLE_WIDTH_PT) <= area.right
                    );
                    assert!(
                        bubble.y >= area.top
                            && bubble.y + f64::from(PET_BUBBLE_HEIGHT_PT) <= area.bottom
                    );
                    assert!(
                        bubble.anchor_x_pt >= 16 && bubble.anchor_x_pt <= PET_BUBBLE_WIDTH_PT - 16
                    );
                }
            }
        }
    }
}
