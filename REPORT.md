# Synapse Rust Performance Benchmark Report

**Date:** 2026-11-18 11:18:32 UTC
**Commit:** 8e6e4a5f249e4bf45bac369a43418c21115a1fdc

## Results

test pagination_offset_deep_page ... bench:      134806 ns/iter (+/- 127)

test pagination_keyset_deep_page ... bench:          61 ns/iter (+/- 0)

test state_resolution_chain_10 ... bench:         278 ns/iter (+/- 16)

test state_resolution_chain_100 ... bench:         280 ns/iter (+/- 3)

test auth_chain_build_10 ... bench:        8599 ns/iter (+/- 23)

