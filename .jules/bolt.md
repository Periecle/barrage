## 2024-05-26 - Eager header lowering causes unnecessary allocations in HTTP hot path
**Learning:** Eagerly parsing and lowering all HTTP headers into a parallel `headers_lower` `Vec` inside the response parser causes unnecessary heap allocations on the critical path, even for requests that don't evaluate headers during checks.
**Action:** Remove `headers_lower` pre-allocation entirely. Evaluate headers lazily over the raw slice by comparing `len()` before falling back to `eq_ignore_ascii_case()` to achieve an allocation-free case-insensitive lookup.
