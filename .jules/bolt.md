## 2024-05-24 - Avoiding clone on headers
**Learning:** We are eagerly cloning lowercased string copies for headers in `build_response` inside `crates/barrage-http/src/h1/codec.rs`, even when no checks need them, wasting CPU and allocations.
**Action:** Wait for checks, and pass around the raw string or references instead, and compare case-insensitively, avoiding allocating `headers_lower`.
