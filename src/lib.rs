pub mod adjust;
pub mod detect;
pub mod error;
pub mod export;
pub mod formats;
pub mod icc;
pub mod image_buf;
pub mod planner;
pub mod rectify;
pub mod scanner;

pub use adjust::{apply_color_adjustments, ColorAdjustments};
pub use icc::{apply_scanner_icc_to_srgb, ScannerIccTransform};
pub use detect::{
    detect_frames, normalize_angle_deg, BackgroundMode, DetectOptions, DetectedBackground,
    DetectedFrame, DetectionResult,
};
pub use error::ScanError;
pub use export::{
    next_output_path, save_scan_image, write_scan_image_to_path, ExportFormat, ExportOptions,
};
pub use formats::{
    match_inner_candidates_mm, match_inner_mm, match_outer_mm, FormatMatch, FormatSpec,
    InstantFormat, STANDARD_FORMATS,
};
pub use image_buf::{BitDepth, ImagePixels, ScanImage, MM_PER_INCH};
pub use planner::{plan_fine_scans, PlannedScanStrip};
pub use rectify::{
    preview_frame_upright, preview_frame_upright_adjusted, rectify_frame,
    rectify_frame_cancellable, RectifyOptions,
};
pub use scanner::{
    discover_scanners, open_scanner, BackendKind, FlatbedScanner, ScanRectMm, ScanRequest,
    ScannerCapabilities, ScannerDescriptor,
};
