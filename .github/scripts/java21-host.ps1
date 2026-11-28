param(
    [Parameter(Mandatory)][ValidateSet('debug', 'release')][string]$BuildProfile
)

$ErrorActionPreference = 'Stop'

$adapterArgs = @('--locked', '--manifest-path', 'tests/java21-host/Cargo.toml')
if ($BuildProfile -eq 'release') { $adapterArgs += '--release' }
cargo clippy --all-targets @adapterArgs -- -D warnings
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$hostArgs = @{ JavaHome = $env:JAVA_HOME }
if ($BuildProfile -eq 'release') { $hostArgs.Release = $true }
./tests/java21-host/run.ps1 @hostArgs
# Synthetic classes for the ten configurations only: no Minecraft artifact is downloaded in CI.
./tests/java21-host/run.ps1 @hostArgs -HookProof
