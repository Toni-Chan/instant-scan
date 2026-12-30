pub mod adjust;
pub mod detect;
pub mod error;
pub mod export;
pub mod formats;
pub mod icc;
pub mod image_buf;
pub mod lut;
pub mod planner;
pub mod rectify;
pub mod scanner;
pub mod settings;

pub use adjust::{apply_color_adjustments, ColorAdjustments};
pub use icc::{apply_scanner_icc_to_srgb, ScannerIccTransform};
pub use detect::{
    detect_frames, normalize_angle_deg, refit_frame_for_format, BackgroundMode, DetectOptions,
    DetectedBackground, DetectedFrame, DetectionResult,
};
pub use error::ScanError;
pub use export::{
    companion_output_path, next_output_path, save_scan_image, write_scan_image_to_path,
    ExportFormat, ExportOptions,
};
pub use formats::{
    match_inner_candidates_mm, match_inner_mm, match_outer_candidates_mm, match_outer_mm,
    FormatMatch, FormatSpec, InstantFormat, STANDARD_FORMATS,
};
pub use image_buf::{BitDepth, ImagePixels, ScanImage, MM_PER_INCH};
pub use lut::{ColorLut, LutInfo};
pub use planner::{
    estimate_fine_scan, plan_fine_scans, plan_fine_scans_for_mode, FineScanEstimate,
    PlannedScanStrip, ScanPassMode,
};
pub use rectify::{
    align_frame_to_inner_window, align_frame_to_outer_edges, fit_outer_card_bounds,
    preview_frame_upright, preview_frame_upright_adjusted, preview_frame_upright_with_reframe,
    process_rectified_frame, rectify_frame, rectify_frame_cancellable, ProcessedFrameOutput,
    RectifyOptions, ReframeOptions,
};
pub use scanner::{
    discover_scanners, discover_scanners_with_escl_urls, open_scanner, rotate_rect_180_mm,
    rotate_scan_image_180_in_bed, BackendKind, FlatbedScanner, OrientedScanner, ScanProgress,
    ScanRectMm, ScanRequest, ScannerCapabilities, ScannerDescriptor,
};
pub use settings::{normalize_bed_flip_deg, normalize_cardinal_deg, AppSettings};
