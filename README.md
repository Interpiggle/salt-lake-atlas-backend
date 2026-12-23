# Salt Lake Atlas Backend (`salt-lake-atlas`)

![License: MITNC-1.0](https://img.shields.io/badge/license-MITNC--1.0-c8ee3b?labelColor=141512)
![Rust](https://img.shields.io/badge/rust-2021-141512)

Self-contained Rust spatial query, thematic mapping, XYZ tile, terrain hillshade, and hybrid vector PDF rendering backend for the **Salt Lake City Spatial Atlas** WebGIS project.

## Highlights

- **Spatial indexing & exact geometry**: `rstar` R-Tree pre-filter + statically linked `geos` (v3.12) + WGS84 ellipsoidal distance/area calculations (`geo`).
- **21 HTTP endpoints**: Layer catalog, query/find/identify/buffers/nearest/geometry/measure/statistics, UTF-8 BOM CSV & GeoJSON export, XYZ tiles (`z=0–20`), on-demand USGS 3DEP terrain hillshade tiles (`z=10–19`), elevation sampling, legends, PNG/JPG/SVG/PDF rendering, and 3-distance park coverage series.
- **Thematic cartography**: `unique`, `equal_interval`, `quantile`, weighted `jenks`, `fixed`, `graduated`, `dot_density` (deterministic & hole-avoiding), and `scaleThemes`.
- **Caching & transport**: Multi-tier LRU caches, concurrent in-flight deduplication, weak `ETag`/304, and automatic gzip compression (≥ 4,096 B).
- **Offline data publisher (`prepare-atlas`)**: Read-only GeoPackage / TIGER importer with atomic publishing (`--features import`).

## Build & Run

```bash
cargo build --release --locked
ATLAS_ADDR=127.0.0.1:8787 ATLAS_DATA=./data ./target/release/salt-lake-atlas
```

See [docs/backend.md](docs/backend.md), [docs/cartography.md](docs/cartography.md), and [docs/performance.md](docs/performance.md) for API details and benchmarks.

## License

Licensed under the **MIT + NO CLAUDE License (MITNC-1.0)** (`LicenseRef-MITNC-1.0`).  
See [LICENSE](LICENSE) for full terms. *Note: MITNC-1.0 is a source-available license that excludes Anthropic, PBC and its affiliates/models/crawlers.*
