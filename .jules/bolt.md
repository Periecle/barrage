## 2024-05-15 - Memory allocation overhead in HTTP Response building
**Learning:** `barrage-http` Response building allocates a `headers_lower` Vec of Strings in `build_response` which clones the header name and value strings just for check evaluation.
**Action:** Eliminate the `headers_lower` Vec by performing case-insensitive string comparisons lazily when a Check is evaluated or by just returning `&str`.
