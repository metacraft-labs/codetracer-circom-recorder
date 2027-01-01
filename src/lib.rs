//! CodeTracer recorder for Circom circuit programs.
//!
//! This crate captures execution traces from Circom circuits by parsing
//! signal declarations and assignments, evaluating them in order, and
//! converting the results into the CodeTracer trace format for debugging
//! and analysis.

pub mod cpp_witness;
pub mod evaluator;
pub mod field;
pub mod includes;
pub mod inputs;
pub mod line_counts;
pub mod recorder;
pub mod recording_files;
pub mod signal_hierarchy;
pub mod source_map;
pub mod tracer;
