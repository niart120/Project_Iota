# -Create を指定した場合も、作成直前に同じ重複検査を行う。
param(
    [Parameter(Mandatory)][string] $Tag,
    [switch] $Create
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = $env:GITHUB_REPOSITORY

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
if (!$Create) { return }

if ($env:GITHUB_REF -cne 'refs/heads/main' -or $env:GITHUB_SHA -notmatch '^[0-9a-f]{40}$') {
    throw 'Expected a main branch run with a full commit SHA.'
}
$zip = Get-Item -LiteralPath $env:IOTA_ZIP
$checksum = Get-Item -LiteralPath "$env:IOTA_ZIP.sha256"
gh release create $Tag --repo $repo --draft --target $env:GITHUB_SHA --title "IOTA $Tag" `
    --generate-notes $zip.FullName $checksum.FullName

$drafts = @(Get-IotaRelease)
if ($drafts.Count -ne 1) { throw "Expected one release for $Tag after creation." }
$draft = $drafts[0]
if (!$draft.draft -or $draft.target_commitish -cne $env:GITHUB_SHA -or $draft.assets.Count -ne 2) {
    throw "Unexpected draft, target or asset count: $($draft.html_url)"
}
foreach ($file in $zip, $checksum) {
    $asset = @($draft.assets | Where-Object name -CEQ $file.Name)
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    if ($asset.Count -ne 1 -or $asset[0].state -ne 'uploaded' -or $asset[0].digest -ne "sha256:$hash") {
        throw "Missing or invalid asset $($file.Name): $($draft.html_url)"
    }
}
"[Draft $Tag]($($draft.html_url))" >> $env:GITHUB_STEP_SUMMARY
