# Restore macOS Clippy coverage for Project workspace preparation

On macOS with Rust 1.95.0, ./dev.py check --lanes clippy stops before linting the runtime. In crates/phoenix-db/src/product_creation/workspace_preparation.rs, the two adjacent fstatx_np and filesec_query_property error branches trigger if_same_then_else, and the valid output argument triggers borrow_as_ptr. The code is present at c5d50b6ea.

Preserve short-circuit evaluation, errno capture, ACL handling and cleanup. Verify the macOS workspace preparation tests and the all-target Clippy lane with warnings denied.
