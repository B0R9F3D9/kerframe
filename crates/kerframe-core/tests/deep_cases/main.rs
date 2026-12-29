//! Deep edge-case integration test suite for `kerframe-core`.
//!
//! Tests are grouped by domain into focused modules so each file stays readable and reviewable:
//! - `part_assets` — assets, tracks, clips, canvas, effects and subtitles;
//! - `part_properties` — every `PropertyChange` variant and JSON round-trips;
//! - `part_keyframes` — interpolation and keyframe editing;
//! - `part_trim_split` — `TrimClip` / `SplitClip` edge cases;
//! - `part_engine` — atomic transactions, events and retired identifiers;
//! - `part_persistence` — `.kerframe.json`, validation invariants and coordinate contracts;
//! - `part_coverage` / `part_coverage_engine` — additional regression coverage (speed,
//!   nonlinear easing, fades, composite transactions, changed entities, failed transactions).

mod support;

mod part_assets;
mod part_coverage;
mod part_coverage_engine;
mod part_engine;
mod part_keyframes;
mod part_persistence;
mod part_persistence_extra;
mod part_properties;
mod part_trim_split;
mod recovery;
