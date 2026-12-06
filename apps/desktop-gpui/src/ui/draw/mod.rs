//! The drawing kit for looks that draw their own controls: pure geometry
//! ([`geometry`]), path painting ([`paint`]), drawn controls that stay
//! accessible ([`controls`]), procedural textures ([`texture`]) and Reduce
//! Motion ([`motion`]). GPUI has two-stop linear gradients, box shadows and
//! paths, but no shaders, radial gradients or filters; the kit fakes depth
//! with layered shadows, gradient bands and bundled-at-build textures.

pub mod controls;
pub mod geometry;
pub mod motion;
pub mod paint;
pub mod texture;
