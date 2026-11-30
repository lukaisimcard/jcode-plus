param([string]$Keep = 'v1.0.1', [string]$Repo = 'lukaisimcard/jcode-plus', [switch]$Delete)
$ErrorActionPreference = 'Stop'
$env:GCM_INTERACTIVE = 'never'
$c = "protocol=https`nhost=github.com`n`n" | git -c credential.interactive=false credential fill
$tok = ($c | Where-Object { $_ -like 'password=*' }) -replace '^password=', ''
$h = @{ Authorization = "token $tok"; 'User-Agent' = 'jcode-plus-release'; Accept = 'application/vnd.github+json' }
$api = "https://api.github.com/repos/$Repo"
$latest = Invoke-RestMethod -Uri "$api/releases/latest" -Headers $h
"latest=$($latest.tag_name) assets=$(($latest.assets | ForEach-Object { "$($_.name)[$($_.digest)]" }) -join ', ')"
if ($latest.tag_name -ne $Keep) { throw "latest is $($latest.tag_name), not $Keep" }
$runs = Invoke-RestMethod -Uri "$api/actions/runs?per_page=5" -Headers $h
$runs.workflow_runs | ForEach-Object { "run $($_.name) $($_.head_branch) $($_.status) $($_.conclusion)" }
$rels = Invoke-RestMethod -Uri "$api/releases?per_page=100" -Headers $h
foreach ($r in $rels) {
    if ($r.tag_name -eq $Keep) { continue }
    if ($Delete) {
        Invoke-RestMethod -Method Delete -Uri "$api/releases/$($r.id)" -Headers $h | Out-Null
        try { Invoke-RestMethod -Method Delete -Uri "$api/git/refs/tags/$($r.tag_name)" -Headers $h | Out-Null } catch { "tag $($r.tag_name): $($_.Exception.Message)" }
        "deleted $($r.tag_name)"
    } else {
        "old release $($r.tag_name)"
    }
}
