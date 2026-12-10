//! Behaviour tests for the byte-offset to line mapping
//! (`codetracer_circom_recorder::source_map`): every byte of a line, its
//! newline included, maps to that line, and the map keeps the source text.

use std::path::Path;

use codetracer_circom_recorder::source_map::SourceMap;

#[test]
fn every_byte_of_a_line_maps_to_that_line() {
    let source = "ab\ncde\n\nf";
    let map = SourceMap::from_source(Path::new("t.circom"), source);
    let lines: Vec<u32> = (0..source.len()).map(|b| map.byte_to_line(b)).collect();
    // a b \n | c d e \n | \n | f
    assert_eq!(lines, vec![1, 1, 1, 2, 2, 2, 2, 3, 4]);
    assert_eq!(map.line_count(), 4);
}

#[test]
fn the_source_text_is_kept() {
    let source = "template T() {}\n";
    let map = SourceMap::from_source(Path::new("t.circom"), source);
    assert_eq!(map.source_code(), source);
}
