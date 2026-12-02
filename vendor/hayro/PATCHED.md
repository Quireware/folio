# hayro 0.5.0, patched for Folio

This directory is hayro 0.5.0 as published on crates.io (<https://github.com/LaurenzV/hayro>, licensed `Apache-2.0 OR MIT`), with one change. The workspace `Cargo.toml` substitutes it for the registry crate through `[patch.crates-io]`, and excludes it from the workspace so that it keeps the optimised dev profile that third-party crates receive.

## The change

In `src/renderer.rs`, where `Renderer::set_paint` draws a tiling pattern into its own pixmap, the tile's width and height are now clamped to `MAX_PIXMAP_SIZE` (3,000 pixels), the limit hayro already applies to the pattern's scale. Upstream sizes the tile from the pattern's `XStep` and `YStep` times that scale without a clamp, so a pattern whose step is far larger than its bounding box asks for a tile of tens of thousands of pixels on each side. Many Packt PDFs paint their first page with such a pattern; drawing one at half size requested 10,000,000,000 bytes, and Android killed Folio. The tile repeats with a period equal to its pixmap, so the clamp shortens the repeat only on a page drawn wider than 3,000 pixels, which Folio's covers and reader pages never are.

hayro 0.6.0 contains the same code, so upgrading does not remove the need for this patch. The investigation, with the measurements, is in `agents/2026-11-25-003-research-slow-pdf-opens-debug.md`, and the regression test is `tiling_pattern_with_a_vast_step_draws_at_a_bounded_size` in `crates/folio-formats/src/pdf_pages.rs`.

## Removing the patch

Delete this directory and the `[patch.crates-io]` entry in the workspace `Cargo.toml` once a published hayro clamps the tile itself and Folio depends on that version; the regression test shows whether it does.
