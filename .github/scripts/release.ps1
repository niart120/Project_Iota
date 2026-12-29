# 梱包前と公開直前に同じ対象・重複検査を行う。
param(
    [Parameter(Mandatory)][string] $Tag,
    [switch] $Publish
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = $env:GITHUB_REPOSITORY
if ($env:GITHUB_REF -cne 'refs/heads/main' -or $env:GITHUB_SHA -cnotmatch '^[0-9a-f]{40}$' -or
    $env:GITHUB_SHA -cne $env:EXPECTED_SHA) {
    throw 'Expected the reviewed main commit SHA.'
}
if ($Tag -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$') { throw "Expected a stable version: $Tag" }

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

$zip = Get-Item -LiteralPath $env:IOTA_ZIP
$checksum = Get-Item -LiteralPath "$env:IOTA_ZIP.sha256"
if ($zip.Name -cne "iota-$Tag-windows-x64.zip") { throw "Unexpected ZIP for $Tag" }
$notes = @()
if ($env:RELEASE_NOTICE) { $notes = @("--notes=$env:RELEASE_NOTICE") }
gh release create $Tag --repo $repo --target $env:GITHUB_SHA --title "IOTA $Tag" `
    --generate-notes @notes $zip.FullName $checksum.FullName

$release = gh api "repos/$repo/releases/tags/$Tag" | ConvertFrom-Json
$commit = gh api "repos/$repo/commits/refs/tags/$Tag" --jq .sha
if ($release.draft -or $release.prerelease -or $release.tag_name -cne $Tag -or
    $commit -cne $env:GITHUB_SHA -or $release.assets.Count -ne 2) {
    throw "Check published release, tag and assets: $($release.html_url)"
}
foreach ($file in $zip, $checksum) {
    $asset = @($release.assets | Where-Object name -CEQ $file.Name)
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    if ($asset.Count -ne 1 -or $asset[0].state -ne 'uploaded' -or $asset[0].digest -ne "sha256:$hash") {
        throw "Missing or invalid asset $($file.Name): $($release.html_url)"
    }
}
"[Release $Tag]($($release.html_url))" >> $env:GITHUB_STEP_SUMMARY
