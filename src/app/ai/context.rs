//! Presentation data for the active composer only. Conversation drafts and
//! history contain the actual attachments, never the decoded thumbnails.
use super::*;
use base64::Engine as _;
use std::cell::OnceCell;
use std::ops::{Deref, DerefMut};

#[derive(Default)]
pub(crate) struct ActiveContext {
    chips: ExplicitContext,
    cached: ContextCache,
}

#[derive(Default)]
struct ContextCache {
    version: Rc<()>,
    tokens: [OnceCell<u64>; 2],
    summaries: OnceCell<Vec<ChipSummary>>,
    preview: RefCell<Option<ChipPreview>>,
}

#[derive(Clone)]
pub(crate) struct ChipPreview {
    key: (usize, bool, bool),
    pub text: gpui::SharedString,
    pub lines: usize,
    pub chars: usize,
    pub redactions: usize,
}

pub(crate) struct ChipSummary {
    pub label: String,
    pub image: Option<Arc<gpui::Image>>,
}

impl From<ExplicitContext> for ActiveContext {
    fn from(chips: ExplicitContext) -> Self {
        Self {
            chips,
            cached: ContextCache::default(),
        }
    }
}

impl Deref for ActiveContext {
    type Target = ExplicitContext;

    fn deref(&self) -> &Self::Target {
        &self.chips
    }
}

impl DerefMut for ActiveContext {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.cached = ContextCache::default();
        &mut self.chips
    }
}

impl ActiveContext {
    pub fn take(&mut self) -> ExplicitContext {
        std::mem::take(self).chips
    }

    /// Chip controls are indexed. A callback retained across a conversation
    /// switch or removal must never affect a different attachment at that index.
    pub fn version(&self) -> Rc<()> {
        self.cached.version.clone()
    }

    pub fn matches_version(&self, version: &Rc<()>) -> bool {
        Rc::ptr_eq(version, &self.cached.version)
    }

    pub fn summaries(&self) -> &[ChipSummary] {
        self.cached.summaries.get_or_init(|| {
            self.chips()
                .iter()
                .map(|chip| ChipSummary {
                    label: chip.summary_label().replace(['\n', '\r', '\t'], " "),
                    image: image_for_chip(chip),
                })
                .collect()
        })
    }

    pub fn dismiss_preview(&self) {
        self.cached.preview.take();
    }

    pub fn preview(&self, index: usize, redact: bool, format: bool) -> Option<ChipPreview> {
        let key = (index, redact, format);
        let mut current = self.cached.preview.borrow_mut();
        if current.as_ref().is_none_or(|p| p.key != key) {
            let chip = self.chips().get(index)?;
            let text = if format {
                chip.render_block_with(redact)
            } else {
                chip.preview_body_with(redact)
            };
            *current = Some(ChipPreview {
                key,
                chars: text.chars().count(),
                lines: text.lines().count().max(1),
                redactions: if redact { chip.redaction_count() } else { 0 },
                text: text.into(),
            });
        }
        current.clone()
    }

    pub(super) fn token_count(&self, redact: bool) -> u64 {
        *self.cached.tokens[usize::from(redact)].get_or_init(|| {
            let text = estimate_tokens(&assemble_user_prompt("", self, redact));
            self.chips().iter().fold(text, |total, chip| match chip {
                ContextChip::Image(image) => total.saturating_add(image.estimated_tokens()),
                _ => total,
            })
        })
    }
}

fn image_for_chip(chip: &ContextChip) -> Option<Arc<gpui::Image>> {
    let ContextChip::Image(image) = chip else {
        return None;
    };
    let format = match image.media_type.as_str() {
        "image/jpeg" => gpui::ImageFormat::Jpeg,
        "image/webp" => gpui::ImageFormat::Webp,
        "image/gif" => gpui::ImageFormat::Gif,
        "image/png" => gpui::ImageFormat::Png,
        _ => return None,
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&image.base64_data)
        .ok()?;
    Some(Arc::new(gpui::Image::from_bytes(format, bytes)))
}
