# rc.38 Linux x86-64 CPU compatibility audit

## Scope and conclusion

Read-only audit of **0518de34141f3e7184c96f896b36eca8670a3eab**, release
**v0.13.2-rc.38**. No production access, credentials inspection, VM/image
operations, release changes, or downloaded-binary execution were performed.
Only this report was written in the shared worktree.

**The published server demonstrably contains non-dispatched AVX instructions
in ordinary SQLite database-opening code. It is not compatible with a CPU
without AVX on that path.** This is substantially stronger evidence than merely
finding AVX in a CPU-dispatched crypto routine. It explains why build identity
can succeed while opening a database fails on the reported Intel J4125
(Goldmont Plus, no AVX/AVX2/BMI/BMI2).

**Coordinator-provided primary fault evidence:** the kernel reported invalid
opcode in the `sqlx-sqlite` worker at ELF VMA `0x1adcf6f`, bytes `c5 fe 6f 00`
(`vmovdqu`); LLDB with the matching `08cabf…` debug asset resolved
`sqlite3_config + 288`. This audit independently verified those exact bytes,
address, and symbol in the checksum-matched assets, but did **not** obtain or
reinspect the kernel/core evidence. On the reported no-AVX CPU, that primary
report identifies the fault as an unsupported AVX instruction, not `ud2` or
ordinary abort. It does not establish a clean migration/rehearsal.

## Exact asset and static inspection

Downloaded public release assets to a private mode-0700 temporary directory;
files were mode 0600 and never executed. SHA-256 was checked **before** ELF
inspection against both release API digests and published `SHA256SUMS`:

| Asset | SHA-256 |
|---|---|
| `phoenix_ide-x86_64-unknown-linux-musl` | `fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc` |
| `phoenix_ide-x86_64-unknown-linux-musl-debug` | `08cabf25628d58558b3c04deb3a1b2cf258dccca23d9783b92fc3ab8d9d1d393` |
| `SHA256SUMS` | `0737b7be6cefc3e556ebbc3b6cd6cb2699cf02149e07288d4697ed6e7dd64d56` |

Both server and separate debug asset carry GNU build ID
`a491eef5cceca53537892ec128bd233077973d73`.

LLVM 21 `llvm-readelf`, `llvm-nm -n -C`, and `llvm-objdump -d` were used as
host-side parsers, not as execution/emulation. The server is ELF64,
little-endian, `EM_X86_64`, type `ET_DYN`, entry `0x2b4608`. `readelf -n`
shows only the build-ID note: **no GNU ISA-baseline property was present**.
Absence of that property is not evidence of baseline compatibility.
`.comment` contains Rust 1.95.0 (`59807616e`, 2026-04-14), GCC 9.4.0, and
GCC Ubuntu 15.2.0-16ubuntu1. Mixed compiler strings do not identify every
object's provenance by themselves.

Addresses below are ELF virtual addresses, **not** ASLR runtime addresses.
Symbol attribution used the matching separate debug asset.

| Address | Symbol / bytes / decoded instruction | Significance |
|---|---|---|
| `0x1b582cd` | `openDatabase`: `c5 fd 6f 05 8b 89 26 00`, `vmovdqa 0x26898b(%rip), %ymm0` | AVX load of initialization constants on normal successful SQLite open path; no CPU feature dispatch at this operation. |
| `0x1b582eb` | `openDatabase`: `c5 fe 7f 83 88 00 00 00`, `vmovdqu %ymm0, 0x88(%rbx)` | AVX store into the new SQLite connection. |
| `0x1b582f7` | `openDatabase`: `c5 f9 6f 05 21 28 21 00`, `vmovdqa 0x212821(%rip), %xmm0` | VEX-encoded 128-bit operation still requires AVX; XMM width does not make this SSE-compatible. |
| `0x1adcf6f` | `sqlite3_config + 288`: `c5 fe 6f 00`, `vmovdqu (%rax), %ymm0` | AVX configuration structure copy; exact coordinator-reported fault address/bytes, independently statically verified. |
| `0x1add3f2` | `sqlite3_initialize`: `c5 f9 ef c0`, `vpxor %xmm0, %xmm0, %xmm0` | AVX here is in an error branch; **not** claimed as the first normal-path fault. |
| `0x1aa162d` | `sqlite3BitvecTestNotNull`: `sarxl %edx, %eax, %eax` | BMI2 in ordinary SQLite code; migration may encounter further failures even after one AVX site. |
| `0x1b6149a` | `BIT_lookBitsFast`: `shlxq %rdx, %rax, %rax` | BMI2 also appears in linked compression code. Not claimed reached during migration. |

`openDatabase` begins at `0x1b581b8`; public `sqlite3_open_v2` is at
`0x1b5875e`. The AVX sequence follows allocation/mutex setup on the successful
open path; the nearby `test $0x2000000, %r14d` concerns open flags and feeds a
conditional move, not an AVX capability guard. There can be an earlier fault
in another callee; this table does not assert execution reached these addresses.

AVX is also present in crypto routines (for example
`aws_lc_0_41_0_sha256_block_data_order_avx`) and Rust's explicitly named
`sha2::sha512::x86::sha512_compress_x86_64_avx2`. Presence in such specialized
routines alone would not prove an invalid baseline. The ordinary SQLite
instructions above are the decisive distinction.

## Source and actual build provenance

All source anchors in this section refer to the exact audited commit, not HEAD.

- `.github/workflows/release.yml`, `build-linux`, lines 357–412:
  x86 matrix runner is **`ubuntu-latest`**, Rust target
  `x86_64-unknown-linux-musl`; installs unpinned distro `musl-tools` with apt;
  selects `CC_x86_64_unknown_linux_musl=x86_64-linux-musl-gcc`.
- Same file, `Build Linux server`, lines 399–412: `cargo rustc -p phoenix_ide
  --bin phoenix_ide --profile release-min --features phoenix_ide/datadog-tracing
  --target ... -- -C link-arg=-Wl,--build-id=sha1`. Package debug overrides
  for `aws-lc-sys`, `libsqlite3-sys`, `ring`, `sys-info`, `zstd-sys`;
  `CARGO_PROFILE_RELEASE_MIN_DEBUG=limited`, `STRIP=none`.
  **No `target-cpu=native`, `-march=native`, Rust CPU feature overrides,
  CFLAGS, or CXXFLAGS are specified by this release path.** The server
  command does not use `--locked` (the browser build does). Lockfile contents
  are therefore source evidence, not by themselves a complete build receipt.
- `.cargo/config.toml`: only TypeScript generation environment settings;
  no CPU flags or custom target/linker. `rust-toolchain.toml`: Rust 1.95.0.
- `Cargo.toml`, `[profile.release-min]`, lines 137–143: release inheritance,
  `lto="fat"`, `opt-level="z"`, `codegen-units=1`, strip/debug defaults
  overridden above. No panic-abort profile setting: default unwind semantics.
- `.github/workflows/release.yml`, `Split and verify Linux server symbols`,
  lines 414–449: splits debug asset, compares build IDs and `.text`, strips,
  attaches debuglink, checks symbol resolution, then runs **only
  `--build-identity`** for the server smoke. This cannot qualify SQLite paths.
- `crates/phoenix-ide/build.rs` and `crates/phoenix-db/build.rs` record Git
  identity; no native CPU compilation flags were found there.

Actual public run:
[47753211452](https://github.com/scottopell/phoenix-ide/actions/runs/47753211452),
x86 build job
[146423503140](https://github.com/scottopell/phoenix-ide/actions/runs/47753211452/job/146423503140).
Downloaded job log establishes:

- `Image: ubuntu-26.04`, image version `20261129.15.1`, image release
  `ubuntu26/20261129.15`.
- Apt fetched **`amd64v3`** packages for `musl`, `musl-dev`, and `musl-tools`,
  version `1.2.5-3build1`; filenames include
  `musl-dev_1.2.5-3build1_amd64v3.deb` and
  `musl-tools_1.2.5-3build1_amd64v3.deb`.
- The logged compile command/environment match the source path above.
- Logged smoke output identifies version `0.13.2-rc.38` and full SHA
  `0518de34141f3e7184c96f896b36eca8670a3eab`.

This is concrete runner/toolchain baseline drift evidence, not evidence of an
explicit Phoenix `native` flag. The log is not verbose compiler output and
does not prove the complete GCC argument list or distinguish compiler defaults
from wrapper specs for every C object. The resulting SQLite AVX/BMI2 is proven
independently by artifact disassembly.

## Native compiler defaults versus restored object cache

**Observed for this exact job:** at `05:35:09.7498043Z` the Rust cache action
logged **`No cache found.`** Its attempted key was
`v0-rust-build-linux-Linux-x64-67f8e3d8-5eea25ad`, restore prefix
`v0-rust-build-linux-Linux-x64-67f8e3d8`. At `05:38:13.9005762Z`, Cargo
logged `Compiling libsqlite3-sys v0.37.0`. Therefore a Rust target/native-object
cache restored across Ubuntu images did **not** cause this rc.38 artifact.
The source checkout was clean, and the job compiled bundled SQLite under the
Ubuntu 26 toolchain. This does not prove exactly which default/specs option
introduced the baseline: the job did not log `gcc -Q --help=target`, musl GCC
wrapper/specs, or verbose SQLite C invocations. The coordinator owns that
compiler probe; its result must be distinguished from these existing logs.

Public action implementation inspected at the exact workflow pin
[`Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6`](https://github.com/Swatinem/rust-cache/tree/6323deb102c322ba6fcbdcafc7e3dddab59af2b6):

- `src/config.ts`, `CacheConfig.new`, lines 69–133: prefix includes job/input
  keys, `os.type()` and `os.arch()` (Linux/x64), **not Ubuntu image version**.
  Environment hash includes Rust compiler version/host/commit and nonempty
  variable names/values matching prefixes `CARGO`, `CC`, `CFLAGS`, `CXX`,
  `CMAKE`, `RUST`, plus user-selected `env-vars`. `CXXFLAGS` matches `CXX`.
- It hashes a `CC` executable's **string value if set**, not that executable's
  contents, version, default target, symlink destination, musl specs, or apt
  package versions. No native compiler subprocess is queried by this code.
  `ImageOS`/`ImageVersion` are not default hashed variables.
- `src/config.ts`, lines 135–263: hashes Cargo manifests/lockfiles and Rust
  configuration separately; restore prefix is set **before** the lockfile
  suffix. Lines 274–276: targets are cached by default.
- `src/restore.ts`, `run`: restores using `[config.restoreKey]` fallback;
  mismatch cleanup does not add compiler/image identity to the key.
- `action.yml` executes `dist/restore.js`; that imports
  `dist/cleanup-BWEbZ6YT.js`. The corresponding shipped chunk was also
  inspected; `CacheConfig` contains the same prefix/env/target logic (for
  example lines 34561–34595 and 34711). This is not an assumption that
  TypeScript source necessarily matches shipped code.

Workflow ordering matters: `.github/workflows/release.yml` line 392 invokes
the cache with no `with` configuration; `CC_x86_64_unknown_linux_musl` and
profile overrides are introduced only at the **later build step**. The actual
cache log lists only `CARGO_HOME`, `CARGO_INCREMENTAL`, `CARGO_TERM_COLOR`
as considered environment variables, plus the Rust versions. Thus even
variables the action knows how to hash were not present at restore time.
Changing only a later shell's CFLAGS would not partition this action's key.
Cargo/build-script invalidation is a separate mechanism and is not evidence
that this cache key binds native compiler identity.

**Future risk, not this incident's cause:** if the Rust/manifests/environment
hash remains equal across an Ubuntu image/compiler upgrade, native target
objects can be restored under the same key. Pinning `ubuntu-24.04` alone does
not make image contents immutable or repair that general cache key omission.

## Dependency and startup boundaries

- `Cargo.lock`: `libsqlite3-sys 0.37.0`, `sqlx-sqlite 0.9.0`, `cc 1.2.65`,
  `aws-lc-rs 1.17.0`, `aws-lc-sys 0.41.0`, `ring 0.17.14`,
  `rustls 0.23.40`, `zstd-sys 2.0.16+zstd.1.5.7`, `sys-info 0.9.1`.
- `crates/phoenix-db/Cargo.toml`: `libsqlite3-sys` with `bundled`; SQLx
  SQLite/runtime-tokio. This compiles bundled SQLite C, rather than relying
  on the target machine's system SQLite. The locally cached exact registry
  version's `build.rs`, `build_bundled`, uses `cc::Build` on `sqlite3/sqlite3.c`
  and `cfg.compile(lib_name)`; its `CARGO_CFG_TARGET_FEATURE` handling is
  for MSVC static CRT, not a Linux x86 CPU-baseline guarantee.
- `crates/phoenix-ide/Cargo.toml`: rustls/tokio-rustls explicitly enable
  `aws_lc_rs`; the release enables Datadog tracing. No allocator replacement
  (`jemalloc`/`mimalloc`) was found in the lockfile. The only repository
  `#[global_allocator]` is the test-only counting wrapper around `System`:
  `api.rs` gates `alloc_guard` with `#[cfg(test)]`. It is not the shipped
  allocator. This does not exonerate all C/runtime code.
- `crates/phoenix-ide/src/main.rs`, `main`: both commands construct Tokio;
  migration calls `migrate_database`, while build identity calls
  `run_server` and returns immediately from its initial identity branch.
- `crates/phoenix-ide/src/lib.rs`, `migrate_database` and
  `open_database_with_migrations`: environment detection, startup timeline,
  `Database::open_observed`, then `run_pending_migrations_observed`, then
  worktree identity reconciliation. `run_server`'s identity return bypasses
  all these database operations. Successful identity does not establish
  migration, SQLite, crypto, or compression compatibility.

## SIGILL versus an intentional abort

The binary also contains `ud2` instructions, so SIGILL alone cannot distinguish
an unsupported ISA from a deliberate trap. Here the coordinator's primary
fault report identifies `c5 fe 6f 00` at `sqlite3_config + 288`, not `ud2`. The separate-symbol `abort` function at `0x1d47b05`
starts by calling with signal **6** (`SIGABRT`); the normal C/Rust abort
mechanism is not evidence for a SIGILL diagnosis. The migration branch
returns its `Result`; the server's fatal-authority exit path is an explicit
exit status 70, not a SIGILL. These observations exclude neither a later
compiler trap nor memory corruption, but give no reason to prefer them over
the independently demonstrated CPU-incompatible SQLite code.

The coordinator supplied the required migration faulting PC/opcode and
matching-debug symbolication; those runtime observations remain attributed to
the coordinator, not to this static audit. A log saying only `Illegal
instruction` or shell status 132 would not have identified the instruction.

## Smallest bounded correction and replacement implication

1. Fix the **x86 release build environment**, not the migration SQL: stop
   allowing `ubuntu-latest` to silently select an amd64v3 native C toolchain.
   Pin a verified baseline-capable runner/toolchain (the adjacent ARM runner
   already pins Ubuntu 24.04), and make the x86 C/C++ baseline explicit
   (`-march=x86-64 -mtune=generic`, target-scoped). A Rust-only
   `-C target-cpu=x86-64` does **not** repair SQLite C or precompiled native
   archives. Merely setting CFLAGS on the existing runner also does not
   establish compatibility of precompiled sysroot/native libraries.
2. Rebuild from clean relevant native artifacts; inspect generated ordinary
   SQLite and other C code plus compiler/sysroot provenance. Do not globally
   reject all AVX bytes: correctly dispatched crypto fast paths are valid.
3. Qualify actual `--migrate-only` and startup on the no-AVX/BMI fixture,
   including the prefix-65 rehearsal. Parent owns those CI/KVM steps.

### Concrete minimal workflow proposal (not applied)

- Change only the x86 `build-linux` matrix runner from `ubuntu-latest` to
  **`ubuntu-24.04`**; leave the existing ARM matrix separate.
- Set `CFLAGS_x86_64_unknown_linux_musl` and
  `CXXFLAGS_x86_64_unknown_linux_musl` to
  **`-march=x86-64 -mtune=generic`** for the build. Prefer job-level env so
  these policy values exist before caching; do not apply x86 flags to ARM.
  The exact cached `cc 1.2.65` implementation applies environment flags last
  (`Build::get_compiler`/compiler construction), allowing this explicit
  baseline to override ordinary earlier compiler arguments. This is not a
  guarantee about handwritten assembly or prebuilt native archives.
- On the **Linux release** Rust cache step, set **`cache-targets: false`**.
  This is the smallest robust way to keep registry/git source caching while
  excluding compiled native objects, without inventing a compiler-fingerprint
  framework. It does cost rebuild time. If compiled target caching is retained
  instead, require a deliberately fresh policy prefix and image/compiler/
  sysroot identity in the restore prefix, not merely the final lockfile key;
  compiler/CFLAGS inputs must exist before the action runs. That alternative
  has a larger correctness contract than disabling target caching here.
- Qualify the resulting exact candidate on the parent's no-AVX migration and
  startup fixture. Log compiler default/specs probe evidence to explain the
  original toolchain change; do not delay the bounded baseline fix on a claim
  of cache reuse that the rc.38 log disproves.

No implementation or publication is authorized by this report. A baseline
fix necessarily produces **new executable bytes, checksum, and matching debug
asset/build ID**. It cannot make the already published `fe72904d…` asset pass.
Any new release/candidate must be bound to its own exact commit and digest;
a local rebuild with an old version string is not evidence about the old
published asset. Do not replace rc.38 in place or transfer its identity and
qualification claims to a rebuilt binary. The failed rc.38 prefix-65 rehearsal
remains failed/blocked until a separately identified candidate passes.
