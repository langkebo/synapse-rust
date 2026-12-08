# Synapse Rust Performance Benchmark Report

**Date:** 2026-12-08 02:36:58 UTC
**Commit:** 26263220aefcf4e00fb0ea170460a6aac8e7a84e

## Results

test pagination_offset_deep_page ... bench:      69,906 ns/iter (+/- 110)

test pagination_keyset_deep_page ... bench:          52 ns/iter (+/- 0)

test state_resolution_chain_10 ... bench:         282 ns/iter (+/- 14)

test state_resolution_chain_100 ... bench:         282 ns/iter (+/- 4)

test auth_chain_build_10 ... bench:       6,300 ns/iter (+/- 86)

