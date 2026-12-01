//! Drawing the GUI at a scale that is not a whole number of screen pixels per GUI pixel.
//!
//! A 1440-line monitor shows a GUI pixel as 4/3, 8/3 or 16/3 screen pixels (see
//! [`crate::widget::scaled`]). Drawn the way whole scales are, with nearest sampling and edges
//! wherever the rasteriser puts them, one texel would be two pixels wide and the next three, a
//! one-pixel line two here and three there: uneven, squashed-looking art. At such a scale the
//! draw list goes through this module instead, which shows the whole-scale picture **magnified
//! with a box filter**: every screen pixel gets the average of what the GUI shows inside it, so
//! a texel, a line or a letter's stem has the same weight wherever it falls.
//!
//! * **Quads** (every axis-aligned quad of the overlay: sprites, plates, lines, glyphs). Each is
//!   one instance, grown to the whole screen pixels it touches. The fragment shader takes the part
//!   of its pixel the quad covers, averages the texels in exactly that part (never a texel outside
//!   the quad's own, so a neighbouring sprite of the sheet cannot bleed in) and multiplies the
//!   alpha by the covered share.
//! * **Shared edges.** Two quads drawn side by side (the halves of a button, the rows of the chat,
//!   the strips of a tooltip) each cover part of the pixel their edge runs through; blended one
//!   after the other they would let the background shine through in a thin line. The builder
//!   looks for a shared edge among the last few quads: an opaque earlier quad is extended under
//!   the later one, and a translucent later quad completes what the earlier one left, which makes
//!   the pixel what one quad over both would have made it.
//! * **Glyphs drawn more than once.** A bold glyph's two copies, and a glyph and its shadow, lie
//!   side by side in the same way. They become one instance whose texels are all of them.
//! * **Item models** (flat icons in slots and the hotbar) keep their geometry, which the
//!   enchantment foil's equal-depth pass needs, and average the texels inside each pixel the same
//!   way; the foil is as strong in a pixel as the model covers it, either layer of a potion or of
//!   dyed armour. Tilted faces (blocks, the player preview) and everything else that is not an
//!   axis-aligned quad are drawn exactly as at a whole scale.
//! * Where a texel is a whole number of pixels anyway (a HUD element at 0.75 on a 4/3 scale,
//!   pictures drawn in the screen's own pixels) the quad's corner goes to a whole pixel and its
//!   texels stay crisp.
//!
//! # Cost
//!
//! Nothing at a whole scale: the renderer asks one `bool`, and on a monitor whose every scale is
//! whole this module's pipelines do not exist (until a video is exported at another height). On any
//! other they are built ahead of the first frame that draws with them
//! ([`crate::widget::UiPhase::prewarm_fractional_scales`]). At a fractional scale there is no extra
//! pass and no extra target. [`list::FractionalList::build`] replaces the vertex upload: a quad is
//! 52 bytes instead of six 36-byte vertices, so there is about four times less to copy, which pays
//! for the building. The fragment shader reads one texel where a pixel lies inside one, and two or
//! four where a texel's edge runs through it (twice that for a glyph with a shadow, instead of
//! shading the pixel twice).

mod draw;
mod list;

pub(crate) use draw::{FractionalParts, FractionalUi};
pub(crate) use list::TextureFacts;
