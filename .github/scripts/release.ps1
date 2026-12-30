# 公開前に 3 環境の配布物を一式として照合する。検査だけなら GitHub には接続しない。
[CmdletBinding(DefaultParameterSetName='Check')]
param(
    [Parameter(Mandatory)][string] $Tag,
    [Parameter(ParameterSetName='Publish')][switch] $Publish,
    [Parameter(ParameterSetName='Inspect')][switch] $Inspect,
    [string] $Directory = 'dist'
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if ($Tag -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+(?<preview>-(alpha|beta|rc)\.[1-9][0-9]*)?\z') {
    throw "Unsupported release tag: $Tag"
}
$prerelease = [bool]$Matches.preview

function Get-IotaAssets {
    $entries = @(Get-ChildItem -LiteralPath $Directory -Force)
    if ($entries.Count -ne 6) { throw 'Expected three archives and three SHA-256 files.' }
    foreach ($target in 'windows-x64.zip', 'linux-x64.tar.gz', 'linux-arm64.tar.gz') {
        $name = "iota-$Tag-$target"
        $archive = Get-Item -LiteralPath (Join-Path $Directory $name)
        $sidecar = Get-Item -LiteralPath (Join-Path $Directory "$name.sha256")
        if ($archive.Name -cne $name -or $sidecar.Name -cne "$name.sha256" -or
            !$archive.Length -or !$sidecar.Length) { throw "Invalid files for $target" }
        $digest = (Get-FileHash -LiteralPath $archive.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $record = (Get-Content -LiteralPath $sidecar.FullName -Raw).TrimEnd()
        if ($record -cne "$digest  $name") { throw "SHA-256 mismatch for $name" }
        $archive
        $sidecar
    }
}

if ($Inspect) { Get-IotaAssets; return }
$repo = $env:GITHUB_REPOSITORY
if ($env:GITHUB_REF -cne 'refs/heads/main' -or $env:GITHUB_SHA -cnotmatch '^[0-9a-f]{40}$' -or
    $env:GITHUB_SHA -cne $env:EXPECTED_SHA) {
    throw 'Expected the reviewed main commit SHA.'
}
function Get-IotaRelease {
    # 公開版だけを返すタグ別 API では Draft を検出できない。
    $pages = gh api "repos/$repo/releases?per_page=100" --paginate --slurp | ConvertFrom-Json
    foreach ($page in $pages) {
        $page | Where-Object tag_name -CEQ $Tag
    }
}

$existing = @(Get-IotaRelease)
if ($existing.Count) {
    foreach ($release in $existing) {
        $kind = if ($release.draft) { 'Draft' } else { 'Published' }
        Write-Host "$kind $Tag ($($release.target_commitish)): $($release.html_url)"
    }
    throw "Release $Tag already exists. Check its target and assets before retrying."
}
$tags = gh api "repos/$repo/tags?per_page=100" --paginate --jq '.[].name'
if ($tags -ccontains $Tag) { throw "Git tag $Tag already exists." }
if (!$Publish) { return }

$files = @(Get-IotaAssets)
$paths = $files.FullName
$notice = "Linux の実機 I/O は Experimental です。動作環境と機器のアクセス権は同梱 README.md を参照してください。"
if ($env:RELEASE_NOTICE) { $notice = "$env:RELEASE_NOTICE`n`n$notice" }
$options = @()
if ($prerelease) { $options = @('--prerelease', '--latest=false') }
gh release create $Tag --repo $repo --target $env:GITHUB_SHA --title "IOTA $Tag" `
    --generate-notes "--notes=$notice" @options @paths

$release = gh api "repos/$repo/releases/tags/$Tag" | ConvertFrom-Json
$commit = gh api "repos/$repo/commits/refs/tags/$Tag" --jq .sha
if ($release.draft -or $release.prerelease -ne $prerelease -or $release.tag_name -cne $Tag -or
    $commit -cne $env:GITHUB_SHA -or $release.assets.Count -ne $files.Count) {
    throw "Check published release, tag and assets: $($release.html_url)"
}
foreach ($file in $files) {
    $asset = @($release.assets | Where-Object name -CEQ $file.Name)
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    if ($asset.Count -ne 1 -or $asset[0].state -ne 'uploaded' -or $asset[0].digest -ne "sha256:$hash") {
        throw "Missing or invalid asset $($file.Name): $($release.html_url)"
    }
}
"[Release $Tag]($($release.html_url))" >> $env:GITHUB_STEP_SUMMARY
"stable=$((!$prerelease).ToString().ToLowerInvariant())" >> $env:GITHUB_OUTPUT
