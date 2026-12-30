# GitHub への通信を置き換え、公開時の引数と公開結果の照合を検査する。
$ErrorActionPreference = 'Stop'
$dir = [IO.Directory]::CreateTempSubdirectory('iota-release-')
$env:GITHUB_REPOSITORY = 'test/iota'
$env:GITHUB_REF = 'refs/heads/main'
$env:GITHUB_SHA = $env:EXPECTED_SHA = 'a' * 40
$env:GITHUB_STEP_SUMMARY = Join-Path $dir 'summary'
$env:GITHUB_OUTPUT = Join-Path $dir 'output'

function gh {
    switch ($args[1]) {
        'repos/test/iota/releases?per_page=100' { '[[]]' }
        'repos/test/iota/tags?per_page=100' { 'v1.0.0' }
        'create' {
            if ($args[2] -cne $versionTag -or
                ($args -ccontains '--prerelease') -ne $preview -or
                ($args -ccontains '--latest=false') -ne $preview) {
                throw "Unexpected release flags for $versionTag"
            }
            $calls.created = $true
        }
        "repos/test/iota/releases/tags/$versionTag" {
            @{
                draft = $false
                prerelease = $reported
                tag_name = $versionTag
                assets = @(Get-ChildItem -LiteralPath $assets | ForEach-Object {
                    @{ name = $_.Name; state = 'uploaded'; digest = "sha256:$((Get-FileHash -LiteralPath $_.FullName).Hash)" }
                })
            } | ConvertTo-Json -Depth 4
        }
        "repos/test/iota/commits/refs/tags/$versionTag" { $env:GITHUB_SHA }
        default { throw "Unexpected gh call: $args" }
    }
}

try {
    foreach ($versionTag in 'v1.3.0-alpha', 'v1.3.0-alpha.01', 'v1.3.0+build') {
        try {
            & "$PSScriptRoot/release.ps1" -Tag $versionTag
            throw "Accepted unsupported tag $versionTag"
        } catch {
            if ($_.Exception.Message -notlike 'Unsupported release tag*') { throw }
        }
    }
    foreach ($versionTag in 'v1.3.0-alpha.1', 'v1.3.0', 'v1.3.0-beta.2', 'v1.3.0-rc.10') {
        $preview = $reported = $versionTag.Contains('-')
        $assets = New-Item -ItemType Directory -Path (Join-Path $dir $versionTag)
        foreach ($suffix in 'windows-x64.zip', 'linux-x64.tar.gz', 'linux-arm64.tar.gz') {
            $name = "iota-$versionTag-$suffix"
            $path = Join-Path $assets $name
            'sample' | Set-Content -LiteralPath $path
            "$((Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant())  $name" | Set-Content -LiteralPath "$path.sha256"
        }
        $calls = @{ created = $false }
        & "$PSScriptRoot/release.ps1" -Tag $versionTag -Publish -Directory $assets
        $expected = if ($preview) { 'stable=false' } else { 'stable=true' }
        if (!$calls.created -or (Get-Content -LiteralPath $env:GITHUB_OUTPUT -Tail 1) -cne $expected) {
            throw "Unexpected Pages decision for $versionTag"
        }
        $reported = !$preview
        try {
            & "$PSScriptRoot/release.ps1" -Tag $versionTag -Publish -Directory $assets
            throw 'Accepted incorrect release type'
        } catch {
            if ($_.Exception.Message -notlike 'Check published release*') { throw }
        }
    }
} finally {
    Remove-Item -LiteralPath $dir.FullName -Recurse -Force
}
