//! One immutable instance per face, shared by the loader, renderer and game overlay.
//! Original unmodified font files. The EXE carries the license in RCDATA 301.
pub static REGULAR: &[u8; 123720] =
    include_bytes!("../../../../Program/Assets/Fonts/Roboto-Regular.ttf");
pub static SEMIBOLD: &[u8; 124288] =
    include_bytes!("../../../../Program/Assets/Fonts/Roboto-SemiBold.ttf");
