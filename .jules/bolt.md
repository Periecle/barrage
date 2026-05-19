## 2026-05-19 - Exact Header Case Matching
**Learning:** The response parser in  allocates and creates  specifically for header checks later. However,  or doing  can be used to optimize the checking without doing eager lowercase allocations for every response header.
**Action:** Modify the response parsing and request handling to avoid deep copying of  into .
## 2025-05-15 - Eager lowercasing of HTTP headers causes unnecessary allocations
**Learning:** In `barrage-http/src/h1/codec.rs`, the response builder clones and lowers all headers into `headers_lower`. This creates unnecessary heap allocations (`Vec` and `String`) for every HTTP response, even if headers are never checked or if only a few are checked. We can avoid this allocation by performing case-insensitive matching during check evaluation instead.
**Action:** Remove `headers_lower` and use `eq_ignore_ascii_case` or similar allocation-free matching.
