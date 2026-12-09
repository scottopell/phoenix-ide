# Default log filter drops logs from extracted crates

`DEFAULT_LOG_FILTER` in `crates/phoenix-ide/src/logging.rs` is `phoenix_ide=debug,tower_http=debug,phoenix_db::observability=warn`. Every crate split out of `phoenix_ide` (`phoenix_llm`, `phoenix_db`, `phoenix_state_machine`, `phoenix_tools`, `phoenix_mcp`, `phoenix_browser`, …) is therefore filtered out of `prod.log` entirely, including `phoenix_llm`'s `error!("LLM streaming request failed")` and the connectivity-probe `warn!` in `phoenix_llm::service::classify_network_failure`. A production `prod.log` had zero `LLM streaming request failed` lines.

The executor now emits its own `Retryable LLM attempt failed` WARN, so retryable LLM failures are visible, but every other warn/error in extracted crates is still silently dropped.

Do: review the log volume of each extracted crate at `info` and `warn`, then extend the default filter (likely `warn` for all workspace crates, `info` where volume is low), avoiding duplicate lines for the same LLM failure (the `phoenix_llm` failure log vs the executor WARN). Add a test that every workspace crate's target is enabled at least at `warn` by the default filter.
