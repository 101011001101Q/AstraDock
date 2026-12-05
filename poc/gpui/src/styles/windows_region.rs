//! Win32 center-style region submission for the caller's own Dock HWND.

use windows::Win32::Foundation::{GetLastError, HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreatePolygonRgn, CreateRectRgn, DeleteObject, SetWindowRgn, HGDIOBJ, HRGN,
    NULLREGION, RGN_AND, RGN_OR, WINDING,
};

use crate::windows::input_region::{
    dock_win32::hwnd_is_window, RegionError, Submission, EMPTY_REGION_RECT, MAX_REGION_RECTS,
};

use super::runtime::CenterRegion;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CenterReceipt {
    pub action: Submission,
    pub contours: usize,
    pub empty: bool,
}

struct OwnedRegion(HRGN);

impl OwnedRegion {
    fn new(handle: HRGN, step: &'static str) -> Result<Self, RegionError> {
        if handle.0.is_null() {
            return Err(last_error(step));
        }
        Ok(Self(handle))
    }

    fn relinquish(mut self) {
        self.0 = HRGN::default();
    }
}

impl Drop for OwnedRegion {
    fn drop(&mut self) {
        if !(self.0).0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ((self.0).0));
            }
        }
    }
}

fn last_error(step: &'static str) -> RegionError {
    RegionError::Win32 {
        code: unsafe { GetLastError().0 },
        step,
    }
}

/// Apply a staged region to the owning Dock HWND. The offset converts client
/// coordinates to the window's outer origin (see input_region::win32).
///
/// Publish the staged CenterFrame only on Ok, including the unchanged-region
/// Ok(None) path. A failure transfers neither the region nor the frame.
pub fn submit(
    region: &CenterRegion,
    hwnd_raw: isize,
    region_revision: u64,
    last_submitted: Option<u64>,
    offset: (i32, i32),
) -> Result<Option<CenterReceipt>, RegionError> {
    if !hwnd_is_window(hwnd_raw) {
        return Err(RegionError::InvalidWindow);
    }
    let action = match last_submitted {
        Some(previous) if previous == region_revision => return Ok(None),
        Some(_) => Submission::Resubmit,
        None => Submission::FirstSubmit,
    };
    let (handle, empty) = build(region, offset)?;
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    if unsafe { SetWindowRgn(hwnd, Some(handle.0), true) } == 0 {
        return Err(last_error("SetWindowRgn(center)"));
    }
    handle.relinquish();
    Ok(Some(CenterReceipt {
        action,
        contours: region.contours.len(),
        empty,
    }))
}

fn build(region: &CenterRegion, offset: (i32, i32)) -> Result<(OwnedRegion, bool), RegionError> {
    if region.contours.len() > MAX_REGION_RECTS {
        return Err(RegionError::TooManyRects {
            count: region.contours.len(),
        });
    }
    if region.clip.is_empty() || region.contours.is_empty() {
        return empty_region();
    }
    let mut shapes = region.contours.iter();
    let combined = polygon(shapes.next().ok_or(RegionError::EmptyRegion)?, offset)?;
    for points in shapes {
        let part = polygon(points, offset)?;
        let result =
            unsafe { CombineRgn(Some(combined.0), Some(combined.0), Some(part.0), RGN_OR) };
        if result.0 == 0 {
            return Err(last_error("CombineRgn(center union)"));
        }
    }
    let clip = region.clip;
    let limit = rect(
        shifted(clip.left, offset.0)?,
        shifted(clip.top, offset.1)?,
        shifted(clip.right, offset.0)?,
        shifted(clip.bottom, offset.1)?,
    )?;
    let result = unsafe { CombineRgn(Some(combined.0), Some(combined.0), Some(limit.0), RGN_AND) };
    if result.0 == 0 {
        return Err(last_error("CombineRgn(center clip)"));
    }
    if result == NULLREGION {
        return empty_region();
    }
    Ok((combined, false))
}

fn polygon(points: &[(i32, i32)], offset: (i32, i32)) -> Result<OwnedRegion, RegionError> {
    if points.len() < 3 || points.len() > 516 {
        return Err(invalid_geometry("invalid center contour"));
    }
    let points = points
        .iter()
        .map(|&(x, y)| {
            Ok(POINT {
                x: shifted(x, offset.0)?,
                y: shifted(y, offset.1)?,
            })
        })
        .collect::<Result<Vec<_>, RegionError>>()?;
    OwnedRegion::new(
        unsafe { CreatePolygonRgn(&points, WINDING) },
        "CreatePolygonRgn(center)",
    )
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Result<OwnedRegion, RegionError> {
    OwnedRegion::new(
        unsafe { CreateRectRgn(left, top, right, bottom) },
        "CreateRectRgn(center)",
    )
}

fn empty_region() -> Result<(OwnedRegion, bool), RegionError> {
    let r = EMPTY_REGION_RECT;
    Ok((rect(r.left, r.top, r.right, r.bottom)?, true))
}

fn shifted(value: i32, offset: i32) -> Result<i32, RegionError> {
    value
        .checked_add(offset)
        .filter(|value| (-0x0400_0000..0x0400_0000).contains(value))
        .ok_or_else(|| invalid_geometry("center region coordinate out of range"))
}

fn invalid_geometry(step: &'static str) -> RegionError {
    RegionError::Win32 { code: 0, step }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::frame::PxRect;
    use crate::styles::{runtime::PhysicalGlyph, Point, Shape};
    use std::f64::consts::FRAC_PI_6;
    use windows::Win32::Graphics::Gdi::PtInRegion;

    fn contains(region: &OwnedRegion, point: (i32, i32)) -> bool {
        unsafe { PtInRegion(region.0, point.0, point.1).as_bool() }
    }

    #[test]
    fn gdi_unions_rotated_shapes_and_clips_the_complete_union() {
        let tile = PhysicalGlyph {
            center: Point::new(100.0, 100.0),
            side: 80.0,
            shape: Shape::RoundedSquare {
                corner_ratio: 0.25,
                screen_rotation: FRAC_PI_6,
            },
        };
        let circle = PhysicalGlyph {
            center: Point::new(210.0, 100.0),
            side: 40.0,
            shape: Shape::Circle,
        };
        let (region, empty) = build(
            &CenterRegion {
                clip: PxRect::new(70, 0, 300, 180),
                contours: vec![tile.contour(), circle.contour()],
            },
            (9, 16),
        )
        .unwrap();

        assert!(!empty);
        assert!(contains(&region, (100 + 9, 100 + 16)));
        assert!(contains(&region, (210 + 9, 100 + 16)));
        assert!(!contains(&region, (69 + 9, 100 + 16)));
        assert!(!contains(&region, (159 + 9, 100 + 16)));
        assert!(!contains(&region, (74 + 9, 60 + 16)));
    }

    #[test]
    fn fully_clipped_contour_becomes_the_offscreen_empty_region() {
        let (region, empty) = build(
            &CenterRegion {
                clip: PxRect::new(0, 0, 10, 10),
                contours: vec![vec![(20, 20), (30, 20), (30, 30), (20, 30)]],
            },
            (1, 1),
        )
        .unwrap();
        assert!(empty);
        assert!(!contains(&region, (5, 5)));
        assert!(contains(&region, (-10, -10)));
    }
}
