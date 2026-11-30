param([string]$Tag = 'v0.1.2', [string]$Repo = 'lukaisimcard/jcode-plus')
$ErrorActionPreference = 'Stop'
$env:GCM_INTERACTIVE = 'never'
$c = "protocol=https`nhost=github.com`n`n" | git -c credential.interactive=false credential fill
$tok = ($c | Where-Object { $_ -like 'password=*' }) -replace '^password=', ''
$h = @{ Authorization = "token $tok"; 'User-Agent' = 'jcode-plus-release'; Accept = 'application/vnd.github+json' }
$api = "https://api.github.com/repos/$Repo"

# Public repository.
$r = Invoke-RestMethod -Method Patch -Uri $api -Headers $h -ContentType 'application/json' -Body (@{ private = $false; homepage = "https://github.com/$Repo/releases/latest" } | ConvertTo-Json)
"repo private=$($r.private)"

$sha = (git rev-parse HEAD).Trim()
$notes = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\dist\release-notes.md'))
try { $rel = Invoke-RestMethod -Uri "$api/releases/tags/$Tag" -Headers $h } catch { $rel = $null }
if (-not $rel) {
    $body = @{ tag_name = $Tag; target_commitish = $sha; name = "jcode+ $($Tag.TrimStart('v'))"; body = $notes; draft = $false; prerelease = $false; make_latest = 'true' } | ConvertTo-Json
    $rel = Invoke-RestMethod -Method Post -Uri "$api/releases" -Headers $h -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body))
}
"release $($rel.html_url)"
$v = $Tag.TrimStart('v')
# Every artifact for this version in dist\ (Windows, plus any Linux/macOS ones copied in from CI).
$files = Get-ChildItem (Join-Path $PSScriptRoot '..\dist') -File | Where-Object { $_.Name -like "jcode-plus-$v-*" -or $_.Name -like "jcode-plus_$($v)_*.deb" } | ForEach-Object Name
foreach ($f in $files) {
    $path = Join-Path $PSScriptRoot "..\dist\$f"
    $existing = $rel.assets | Where-Object { $_.name -eq $f }
    if ($existing) { Invoke-RestMethod -Method Delete -Uri "$api/releases/assets/$($existing.id)" -Headers $h | Out-Null }
    $up = "https://uploads.github.com/repos/$Repo/releases/$($rel.id)/assets?name=$f"
    $a = Invoke-RestMethod -Method Post -Uri $up -Headers $h -ContentType 'application/octet-stream' -InFile $path
    "uploaded $($a.name) $([math]::Round($a.size / 1MB, 1)) MB"
}
