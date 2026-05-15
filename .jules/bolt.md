## 2024-05-18 - Eager Header Allocation in HTTP Client
**Learning:** Eagerly cloning and lowercasing HTTP headers (`Response.headers_lower`) on every request adds unnecessary heap allocations to the hot path, especially when headers might never be checked.
**Action:** Avoid eager allocations by evaluating checks directly against the original header strings using length-matching before `eq_ignore_ascii_case()`, or allocation-free byte window comparisons for substrings.
