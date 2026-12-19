// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Data returned by the Lantern Design-to-Presentation model adapter.

use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
pub struct Slide {
    /// Page size in points.
    pub size: (f64, f64),
    pub name: String,
    /// Model shapes in stacking order.
    pub shapes: Vec<lantern_pptx::Shape>,
    /// Media names keyed by picture shape id.
    pub media: HashMap<u32, (String, Option<String>)>,
}

#[derive(Clone, Debug)]
pub struct Media {
    pub name: String,
    pub bytes: Vec<u8>,
}
