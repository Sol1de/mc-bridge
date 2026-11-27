param(
    [Parameter(Mandatory = $true)][string]$JavaHome,
    [switch]$Release,
    [switch]$Offline,
    [switch]$HookProof,
    [string[]]$HookArtifacts = @(),
    [string]$HookArtifactLibraries
)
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

if ($HookProof) {
    $asmExports = @(
        '--add-exports', 'java.base/jdk.internal.org.objectweb.asm=ALL-UNNAMED',
        '--add-exports', 'java.base/jdk.internal.org.objectweb.asm.commons=ALL-UNNAMED'
    )
    $manifest = Join-Path $outputDir 'hook-proof.mf'
    $agent = Join-Path $outputDir 'hook-proof.jar'
    "Premain-Class: HookHost`nCan-Retransform-Classes: true`n" | Set-Content -Encoding ascii $manifest
    & "$JavaHome\bin\javac.exe" @asmExports -d $outputDir "$PSScriptRoot\HookHost.java" "$PSScriptRoot\HookTransform.java" "$PSScriptRoot\HookScheduler.java"
    if ($LASTEXITCODE -ne 0) { throw 'Technical hook host compilation failed' }
    & "$JavaHome\bin\jar.exe" cfm $agent $manifest -C $outputDir HookHost.class
    if ($LASTEXITCODE -ne 0) { throw 'Technical hook agent packaging failed' }
    $artifactArgs = $HookArtifacts
    if ($HookArtifactLibraries) { $artifactArgs += "--libraries=$HookArtifactLibraries" }
    & "$JavaHome\bin\java.exe" -Xcheck:jni -Xverify:all @asmExports "-javaagent:$agent" -cp $outputDir HookHost "$projectRoot\target\$profile\mc_bridge_session_host.dll" @artifactArgs
    if ($LASTEXITCODE -ne 0) { throw 'Real JVM hook proof failed' }
    return
}

& "$JavaHome\bin\javac.exe" -d $outputDir "$PSScriptRoot\SessionHost.java" "$PSScriptRoot\PlayerFixture.java"
if ($LASTEXITCODE -ne 0) { throw 'Technical Java host compilation failed' }

& "$JavaHome\bin\java.exe" -Xcheck:jni -cp $outputDir SessionHost "$projectRoot\target\$profile\mc_bridge_session_host.dll" $outputDir
if ($LASTEXITCODE -ne 0) { throw 'Real JVM session check failed' }
