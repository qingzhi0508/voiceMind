param(
  [Parameter(Mandatory = $true)]
  [string]$Version,

  [Parameter(Mandatory = $true)]
  [string]$ArtifactUrl,

  [Parameter(Mandatory = $true)]
  [string]$SignaturePath,

  [string]$Platform = "windows-x86_64",
  [string]$NotesPath,
  [string]$OutputPath = "latest.json",
  [string]$PubDate = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ"),

  # Merge support: download existing manifest from GitHub Release
  [string]$Repo,
  [string]$Tag
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $SignaturePath)) {
  throw "Signature file not found: $SignaturePath"
}

$signature = (Get-Content -LiteralPath $SignaturePath -Raw).Trim()
$notes = ""

if ($NotesPath) {
  if (-not (Test-Path -LiteralPath $NotesPath)) {
    throw "Notes file not found: $NotesPath"
  }
  $notes = [System.IO.File]::ReadAllText($NotesPath)
}

# ============================================================
# Merge logic: preserve other platforms' entries
# ============================================================

$platforms = [ordered]@{}

if ($Repo -and $Tag) {
  Write-Host "Attempting to download existing latest.json from $Repo release $Tag ..."

  $tempDir = [System.IO.Path]::GetTempPath()
  $tempManifest = Join-Path $tempDir "latest.json"
  $downloaded = $false

  try {
    $downloadArgs = @("release", "download", $Tag, "--repo", $Repo, "--pattern", "latest.json", "--dir", $tempDir, "--clobber")
    & gh @downloadArgs 2>$null
    if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $tempManifest)) {
      $downloaded = $true
    }
  } catch {
    # Release or manifest doesn't exist yet — that's fine
    Write-Host "No existing manifest found (first platform publish)."
  }

  if ($downloaded) {
    # Read as UTF-8 (auto-detects BOM). Get-Content's default encoding on
    # Windows PowerShell 5.1 mangles multibyte chars (e.g. Chinese release
    # notes from another platform's manifest) and breaks ConvertFrom-Json.
    $existing = [System.IO.File]::ReadAllText($tempManifest) | ConvertFrom-Json

    # Version check: abort if existing version is newer
    $existingVersion = [string]$existing.version
    if ($existingVersion -and ($existingVersion -ne $Version)) {
      try {
        $existingVer = [version]$existingVersion
        $newVer = [version]$Version
        if ($existingVer -gt $newVer) {
          throw "Existing manifest version ($existingVersion) is newer than the version being published ($Version). Cannot downgrade."
        }
      } catch {
        if ($_.Exception.Message -like "*Cannot downgrade*") {
          throw $_
        }
        # Non-semver comparison: just warn
        Write-Host "Warning: Existing version '$existingVersion' differs from '$Version'. Proceeding with merge." -ForegroundColor Yellow
      }
    }

    # Merge existing platform entries
    if ($existing.platforms) {
      $existing.platforms.PSObject.Properties | ForEach-Object {
        $platKey = $_.Name
        $platEntry = $_.Value

        # Validate existing entry
        if (-not $platEntry.signature -or -not $platEntry.url) {
          Write-Host "Warning: Discarding malformed platform entry '$platKey' (missing signature or url)." -ForegroundColor Yellow
          return
        }

        $platforms[$platKey] = [ordered]@{
          signature = [string]$platEntry.signature
          url = [string]$platEntry.url
        }
      }
      Write-Host "Merged $($platforms.Count) existing platform entry/entries."
    }

    # Use existing notes if no new notes provided
    if (-not $notes -and $existing.notes) {
      $notes = [string]$existing.notes
    }

    # Use existing pub_date if it's newer
    if ($existing.pub_date) {
      # Keep the provided PubDate (current time) as it's always freshest
    }

    Remove-Item -LiteralPath $tempManifest -Force -ErrorAction SilentlyContinue
  }
}

# Add or overwrite the current platform entry
$platforms[$Platform] = [ordered]@{
  signature = $signature
  url = $ArtifactUrl
}

$manifest = [ordered]@{
  version = $Version
  notes = $notes
  pub_date = $PubDate
  platforms = $platforms
}

$directory = Split-Path -Parent $OutputPath
if ($directory) {
  New-Item -ItemType Directory -Force -Path $directory | Out-Null
}

# Write UTF-8 WITHOUT BOM. Set-Content uses the system default encoding on
# Windows PowerShell 5.1, corrupting non-ASCII notes; a BOM also trips
# serde_json on the Tauri client side when it parses latest.json.
$json = $manifest | ConvertTo-Json -Depth 6
$utf8NoBom = New-Object System.Text.UTF8Encoding $false
[System.IO.File]::WriteAllText($OutputPath, $json, $utf8NoBom)

$platList = ($platforms.Keys -join ", ")
Write-Host "Updater manifest written to $OutputPath ($($platforms.Count) platform(s): $platList)"
