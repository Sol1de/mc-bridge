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

# Verify checked-in Java helper .class files match java/src/*.java.
$javaSrcDir = Join-Path $projectRoot 'java\src'
$javaBytecodeDir = Join-Path $projectRoot 'java\bytecode'
$verifyDir = Join-Path $outputDir 'verify-java-helpers'
if (Test-Path $verifyDir) { Remove-Item -Recurse -Force $verifyDir }
New-Item -ItemType Directory -Force -Path $verifyDir | Out-Null
& "$JavaHome\bin\javac.exe" -g:none --patch-module "java.base=$javaSrcDir" -d $verifyDir `
    "$javaSrcDir\GameTask.java" "$javaSrcDir\McBridgeHooks.java" "$javaSrcDir\McBridgeTiming.java" "$javaSrcDir\BridgeTransform.java"
if ($LASTEXITCODE -ne 0) { throw 'Java helper verification compile failed' }
$compiledClasses = Get-ChildItem -Recurse -Path $verifyDir -Filter '*.class'
$committedClasses = Get-ChildItem -Path $javaBytecodeDir -Filter '*.class'
if ($compiledClasses.Count -ne $committedClasses.Count) {
    throw "Committed java/bytecode/*.class count ($($committedClasses.Count)) does not match compiled helpers ($($compiledClasses.Count))"
}
foreach ($compiled in $compiledClasses) {
    $committed = Join-Path $javaBytecodeDir $compiled.Name
    if (-not (Test-Path $committed)) { throw "Missing committed class file: $committed" }
    $compiledBytes = [System.IO.File]::ReadAllBytes($compiled.FullName)
    $committedBytes = [System.IO.File]::ReadAllBytes($committed)
    if ($compiledBytes.Length -ne $committedBytes.Length -or -not [System.Linq.Enumerable]::SequenceEqual($compiledBytes, $committedBytes)) {
        throw "Committed $committed is out of date with its .java source; recompile with javac -g:none"
    }
}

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

& "$JavaHome\bin\javac.exe" -d $outputDir "$PSScriptRoot\SessionHost.java" "$PSScriptRoot\PlayerFixture.java" "$PSScriptRoot\LegacyFixture.java"
if ($LASTEXITCODE -ne 0) { throw 'Technical Java host compilation failed' }

& "$JavaHome\bin\java.exe" -Xcheck:jni -cp $outputDir SessionHost "$projectRoot\target\$profile\mc_bridge_session_host.dll" $outputDir
if ($LASTEXITCODE -ne 0) { throw 'Real JVM session check failed' }
