param(
    [Parameter(Mandatory)][ValidateSet('debug', 'release')][string]$BuildProfile
)

$ErrorActionPreference = 'Stop'

# jvm-link/jvmti is always on in mc-bridge: no feature matrix.
$cargoArgs = @('--locked')
if ($BuildProfile -eq 'release') { $cargoArgs += '--release' }
cargo clippy --all-targets @cargoArgs -- -D warnings
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo doc --no-deps @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo package --locked
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
# The in-game harness only runs inside a local game (docs/testing/ingame-harness.md); CI keeps it lint-clean and unit-tested.
cargo clippy --all-targets --manifest-path tests/ingame-harness/Cargo.toml @cargoArgs -- -D warnings
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --manifest-path tests/ingame-harness/Cargo.toml @cargoArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
