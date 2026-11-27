param([Parameter(Mandatory = $true)][string]$JavaHome, [switch]$Release, [switch]$Offline)
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path "$PSScriptRoot\..\..").Path
$outputDir = Join-Path $projectRoot 'target\java21-host'
New-Item -ItemType Directory -Force -Path $outputDir | Out-Null

$buildArgs = @('--locked')
if ($Offline) { $buildArgs += '--offline' }
if ($Release) { $buildArgs += '--release' }
$profile = if ($Release) { 'release' } else { 'debug' }

cargo build --manifest-path "$PSScriptRoot\Cargo.toml" --target-dir "$projectRoot\target" @buildArgs
if ($LASTEXITCODE -ne 0) { throw 'Technical JNI adapter build failed' }

& "$JavaHome\bin\javac.exe" -d $outputDir "$PSScriptRoot\SessionHost.java"
if ($LASTEXITCODE -ne 0) { throw 'Technical Java host compilation failed' }

& "$JavaHome\bin\java.exe" -Xcheck:jni -cp $outputDir SessionHost "$projectRoot\target\$profile\mc_bridge_session_host.dll"
if ($LASTEXITCODE -ne 0) { throw 'Real JVM session check failed' }
