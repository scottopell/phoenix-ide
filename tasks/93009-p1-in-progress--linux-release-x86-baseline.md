# Constrain Linux release native compilation to baseline x86-64

Separate the minimal release build correction from draft migration qualification PR1423. Use explicit target-scoped C/C++ baseline flags before cache setup, Ubuntu24 x86 runner, and no restored native target objects. Preserve arm64 and release trust/version/tag behavior. Validate focused workflow tests and normal CI. No merge, tag, publication or deploy.
