use core::ptr;
use log::{error, warn};
use uefi::{graphics::{GraphicsOutputModeInfo, GraphicsPixelFormat}, status::Status};

use crate::os::OsVideoMode;
use crate::os::uefi::display::Output;

pub struct VideoModeIter {
    output_opt: Option<Output>,
    i: u32,
}

impl VideoModeIter {
    pub fn new(output_opt: Option<Output>) -> Self {
        Self { output_opt, i: 0 }
    }
}

impl Iterator for VideoModeIter {
    type Item = OsVideoMode;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(ref mut output) = self.output_opt {
            while self.i < output.0.Mode.MaxMode {
                let id = self.i;
                self.i += 1;

                let mut mode_ptr = ::core::ptr::null_mut();
                let mut mode_size = 0;
                match (output.0.QueryMode)(output.0, id, &mut mode_size, &mut mode_ptr) {
                    Status::SUCCESS => (),
                    err => {
                        error!("Failed to read mode {}: {:?}", id, err);
                        continue;
                    }
                }

                //TODO: ensure mode_size is set correctly
                let mode = unsafe { ptr::read(mode_ptr) };

                let width = mode.HorizontalResolution;
                let height = mode.VerticalResolution;
                let stride = mode.PixelsPerScanLine;

                return Some(OsVideoMode {
                    id,
                    width,
                    height,
                    stride,
                    // Base is retrieved later by setting the mode
                    base: 0,
                    rgbx: pixel_format_is_rgbx(&mode),
                });
            }
        }

        None
    }
}

/// True when the GOP framebuffer holds R,G,B,X bytes. BGRX is the default
/// (and the fallback for BitMask modes that are neither, and for BltOnly).
pub fn pixel_format_is_rgbx(info: &GraphicsOutputModeInfo) -> bool {
    match info.PixelFormat {
        GraphicsPixelFormat::PixelRedGreenBlueReserved8BitPerColor => true,
        GraphicsPixelFormat::PixelBlueGreenRedReserved8BitPerColor => false,
        GraphicsPixelFormat::PixelBitMask => {
            let m = &info.PixelInformation;
            if m.RedMask == 0x0000_00FF && m.GreenMask == 0x0000_FF00 && m.BlueMask == 0x00FF_0000 {
                true
            } else {
                if !(m.RedMask == 0x00FF_0000 && m.GreenMask == 0x0000_FF00 && m.BlueMask == 0x0000_00FF) {
                    warn!(
                        "GOP BitMask r={:#x} g={:#x} b={:#x} is not 8-bit RGB/BGR, assuming BGRX",
                        m.RedMask, m.GreenMask, m.BlueMask
                    );
                }
                false
            }
        }
        other => {
            warn!("GOP pixel format {:?} has no linear framebuffer, assuming BGRX", other);
            false
        }
    }
}
