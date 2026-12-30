# Ailand Guard Session Importer (Playnite PowerShell 5.1 Script Extension)
# Consumes %LOCALAPPDATA%\AilandGuard\sessions_queue.jsonl on Playnite startup
# (0 MB overhead while Playnite is closed; never touches LiteDB directly).

function Get-AilandGuardDir {
    return (Join-Path $env:LOCALAPPDATA 'AilandGuard')
}

function Find-ExeInDir {
    param(
        [string]$Dir,
        [string]$ExeLower,
        [int]$Depth = 0,
        [int]$MaxDepth = 4
    )
    if ([string]::IsNullOrWhiteSpace($Dir) -or -not (Test-Path -LiteralPath $Dir -PathType Container)) {
        return $false
    }
    try {
        $files = [System.IO.Directory]::GetFiles($Dir)
        foreach ($f in $files) {
            if ([System.IO.Path]::GetFileName($f).ToLowerInvariant() -eq $ExeLower) {
                return $true
            }
        }
        if ($Depth -ge $MaxDepth) {
            return $false
        }
        $subs = [System.IO.Directory]::GetDirectories($Dir)
        foreach ($sub in $subs) {
            $leaf = [System.IO.Path]::GetFileName($sub).ToLowerInvariant()
            if ($leaf -eq '_commonredist' -or $leaf -eq 'directx' -or $leaf -eq 'redist' -or $leaf -eq 'crashhandler') {
                continue
            }
            if (Find-ExeInDir -Dir $sub -ExeLower $ExeLower -Depth ($Depth + 1) -MaxDepth $MaxDepth) {
                return $true
            }
        }
    } catch {
        return $false
    }
    return $false
}

function Find-MatchingGame {
    param(
        $Games,
        [string]$ExeLower,
        [hashtable]$DirCache
    )
    # Pass 1: exact executable filename match inside configured GameActions.
    foreach ($g in $Games) {
        if (-not $g.GameActions) {
            continue
        }
        foreach ($act in $g.GameActions) {
            if (-not $act.Path) {
                continue
            }
            $rawPath = [string]$act.Path
            if ($g.InstallDirectory) {
                $rawPath = $rawPath.Replace('{InstallDir}', [string]$g.InstallDirectory)
            }
            $rawPath = $rawPath.Trim('"').Trim()
            if ($rawPath.ToLowerInvariant().StartsWith('steam://') -or
                $rawPath.ToLowerInvariant().StartsWith('http://') -or
                $rawPath.ToLowerInvariant().StartsWith('https://')) {
                continue
            }
            try {
                $leaf = [System.IO.Path]::GetFileName($rawPath).ToLowerInvariant()
                if ($leaf -eq $ExeLower) {
                    return $g
                }
            } catch { }
        }
    }

    # Pass 2: recursive InstallDirectory scan up to depth 4; require a UNIQUE match so generic
    # executable names (game.exe, launcher.exe) never misattribute playtime.
    $dirMatches = @()
    foreach ($g in $Games) {
        $dir = [string]$g.InstallDirectory
        if ([string]::IsNullOrWhiteSpace($dir)) {
            continue
        }
        $cacheKey = "$($dir.ToLowerInvariant())|$ExeLower"
        if ($DirCache.ContainsKey($cacheKey)) {
            if ($DirCache[$cacheKey]) {
                $dirMatches += $g
            }
            continue
        }
        $hit = Find-ExeInDir -Dir $dir -ExeLower $ExeLower -Depth 0 -MaxDepth 4
        $DirCache[$cacheKey] = $hit
        if ($hit) {
            $dirMatches += $g
        }
    }
    if ($dirMatches.Count -eq 1) {
        return $dirMatches[0]
    }

    # Pass 3: unique normalized name match (exe stem vs Game.Name).
    $stem = [System.IO.Path]::GetFileNameWithoutExtension($ExeLower).ToLowerInvariant()
    if ($stem.Length -ge 3) {
        $nameMatches = @()
        foreach ($g in $Games) {
            $gn = ([string]$g.Name).Trim().ToLowerInvariant()
            if ($gn -eq $stem) {
                $nameMatches += $g
            }
        }
        if ($nameMatches.Count -eq 1) {
            return $nameMatches[0]
        }
    }
    return $null
}

function Import-AilandGuardSessions {
    param(
        [string]$QueuePath = '',
        [string]$ArchivePath = '',
        [string]$UnmatchedPath = '',
        $Api = $null
    )

    if (-not $Api) {
        $Api = $PlayniteApi
    }
    $guardDir = Get-AilandGuardDir
    if ([string]::IsNullOrWhiteSpace($QueuePath)) {
        $QueuePath = Join-Path $guardDir 'sessions_queue.jsonl'
    }
    if ([string]::IsNullOrWhiteSpace($ArchivePath)) {
        $ArchivePath = Join-Path $guardDir 'sessions_imported.jsonl'
    }
    if ([string]::IsNullOrWhiteSpace($UnmatchedPath)) {
        $UnmatchedPath = Join-Path $guardDir 'sessions_unmatched.jsonl'
    }

    $result = @{
        Imported  = 0
        Unmatched = 0
        Skipped   = 0
        TotalSecs = [uint64]0
        Error     = ''
    }

    $queueDir = Split-Path -Parent $QueuePath
    if (-not $queueDir) { $queueDir = $guardDir }

    # Atomically claim the live queue AND previously unmatched sessions so games added to
    # Playnite later automatically import their queued playtime without permanent loss.
    $processingFiles = New-Object System.Collections.Generic.List[string]
    if (Test-Path -LiteralPath $queueDir -PathType Container) {
        $leftovers = Get-ChildItem -LiteralPath $queueDir -Filter 'sessions_processing_*.jsonl' -File -ErrorAction SilentlyContinue | Sort-Object Name
        foreach ($lf in $leftovers) {
            $processingFiles.Add($lf.FullName)
        }
    }
    $stamp = [System.DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    if (Test-Path -LiteralPath $UnmatchedPath -PathType Leaf) {
        $uItem = Get-Item -LiteralPath $UnmatchedPath -ErrorAction SilentlyContinue
        if ($uItem -and $uItem.Length -gt 0) {
            $uClaimed = Join-Path $queueDir "sessions_processing_unmatched_${stamp}_${PID}.jsonl"
            for ($try = 0; $try -lt 5; $try++) {
                try {
                    [System.IO.File]::Move($UnmatchedPath, $uClaimed)
                    $processingFiles.Add($uClaimed)
                    break
                } catch {
                    Start-Sleep -Milliseconds 60
                }
            }
        }
    }
    if (Test-Path -LiteralPath $QueuePath -PathType Leaf) {
        $qItem = Get-Item -LiteralPath $QueuePath -ErrorAction SilentlyContinue
        if ($qItem -and $qItem.Length -gt 0) {
            $claimed = Join-Path $queueDir "sessions_processing_${stamp}_${PID}.jsonl"
            for ($try = 0; $try -lt 5; $try++) {
                try {
                    [System.IO.File]::Move($QueuePath, $claimed)
                    $processingFiles.Add($claimed)
                    break
                } catch {
                    Start-Sleep -Milliseconds 60
                }
            }
        }
    }
    if ($processingFiles.Count -eq 0) {
        return $result
    }

    $nonEmpty = New-Object System.Collections.Generic.List[string]
    foreach ($pf in $processingFiles) {
        $lines = Get-Content -LiteralPath $pf -Encoding UTF8 -ErrorAction SilentlyContinue
        if ($lines) {
            foreach ($line in $lines) {
                if (-not [string]::IsNullOrWhiteSpace($line)) {
                    $nonEmpty.Add($line)
                }
            }
        }
    }
    if ($nonEmpty.Count -eq 0) {
        foreach ($pf in $processingFiles) {
            Remove-Item -LiteralPath $pf -Force -ErrorAction SilentlyContinue
        }
        return $result
    }

    # Deduplicate against previously imported (exe_lower, started_unix) keys so crash recovery
    # never double-counts playtime.
    $seenKeys = New-Object 'System.Collections.Generic.HashSet[string]'
    if (Test-Path -LiteralPath $ArchivePath -PathType Leaf) {
        $archLines = Get-Content -LiteralPath $ArchivePath -Encoding UTF8 -ErrorAction SilentlyContinue
        if ($archLines) {
            foreach ($al in $archLines) {
                if ([string]::IsNullOrWhiteSpace($al)) { continue }
                try {
                    $ar = $al | ConvertFrom-Json
                    $ak = "$(([string]$ar.exe).Trim().ToLowerInvariant())|$([int64]$ar.started_unix)"
                    $null = $seenKeys.Add($ak)
                } catch {}
            }
        }
    }

    $games = New-Object System.Collections.Generic.List[object]
    foreach ($item in $Api.Database.Games) {
        if ($null -ne $item) {
            $games.Add($item)
        }
    }
    $dirCache = @{}
    $importedLines = New-Object System.Collections.Generic.List[string]
    $unmatchedLines = New-Object System.Collections.Generic.List[string]
    $unmatchedKeys = New-Object 'System.Collections.Generic.HashSet[string]'

    $buf = $Api.Database.BufferedUpdate()
    try {
        foreach ($line in $nonEmpty) {
            $rec = $null
            try {
                $rec = $line | ConvertFrom-Json
            } catch {
                $result.Skipped += 1
                continue
            }
            $exe = ([string]$rec.exe).Trim()
            $dur = [int64]0
            $startedUnix = [int64]0
            $endedUnix = [int64]0
            try { $dur = [int64]$rec.duration_secs } catch { $dur = 0 }
            try { $startedUnix = [int64]$rec.started_unix } catch { $startedUnix = 0 }
            try { $endedUnix = [int64]$rec.ended_unix } catch { $endedUnix = 0 }
            if ([string]::IsNullOrWhiteSpace($exe) -or $dur -le 0) {
                $result.Skipped += 1
                continue
            }

            $exeLower = $exe.ToLowerInvariant()
            $dedupKey = "$exeLower|$startedUnix"
            if ($startedUnix -gt 0 -and $seenKeys.Contains($dedupKey)) {
                $result.Skipped += 1
                continue
            }

            $game = Find-MatchingGame -Games $games -ExeLower $exeLower -DirCache $dirCache
            if (-not $game) {
                if ($startedUnix -le 0 -or $unmatchedKeys.Add($dedupKey)) {
                    $result.Unmatched += 1
                    $unmatchedLines.Add($line)
                } else {
                    $result.Skipped += 1
                }
                continue
            }

            $prevTime = [uint64]0
            if ($null -ne $game.Playtime) {
                $prevTime = [uint64]$game.Playtime
            }
            $game.Playtime = $prevTime + [uint64]$dur

            if ($endedUnix -gt 0) {
                $endedLocal = [System.DateTimeOffset]::FromUnixTimeSeconds($endedUnix).LocalDateTime
                if ($null -eq $game.LastActivity -or $endedLocal -gt [datetime]$game.LastActivity) {
                    $game.LastActivity = $endedLocal
                }
            }

            $Api.Database.Games.Update($game)
            if ($startedUnix -gt 0) { $null = $seenKeys.Add($dedupKey) }
            $result.Imported += 1
            $result.TotalSecs += [uint64]$dur
            $audit = [PSCustomObject]@{
                exe           = $exe
                game_id       = [string]$game.Id
                game_name     = [string]$game.Name
                started_unix  = $startedUnix
                ended_unix    = $endedUnix
                duration_secs = $dur
            } | ConvertTo-Json -Compress
            $importedLines.Add($audit)
        }
    } catch {
        $result.Error = $_.Exception.Message
        if ($__logger) {
            $__logger.Error("AilandSessionImporter error: $($result.Error)")
        }
        # Leave processing files intact so no sessions are lost on unexpected DB failure.
        return $result
    } finally {
        if ($buf) {
            $buf.Dispose()
        }
    }

    if ($importedLines.Count -gt 0) {
        $archDir = Split-Path -Parent $ArchivePath
        if ($archDir -and -not (Test-Path -LiteralPath $archDir)) {
            New-Item -ItemType Directory -Path $archDir -Force | Out-Null
        }
        Add-Content -LiteralPath $ArchivePath -Value $importedLines -Encoding UTF8
    }
    if ($unmatchedLines.Count -gt 0) {
        $unmDir = Split-Path -Parent $UnmatchedPath
        if ($unmDir -and -not (Test-Path -LiteralPath $unmDir)) {
            New-Item -ItemType Directory -Path $unmDir -Force | Out-Null
        }
        $unmTmp = "$UnmatchedPath.tmp"
        Set-Content -LiteralPath $unmTmp -Value $unmatchedLines -Encoding UTF8
        if (Test-Path -LiteralPath $UnmatchedPath) {
            Remove-Item -LiteralPath $UnmatchedPath -Force -ErrorAction SilentlyContinue
        }
        [System.IO.File]::Move($unmTmp, $UnmatchedPath)
    }

    foreach ($pf in $processingFiles) {
        Remove-Item -LiteralPath $pf -Force -ErrorAction SilentlyContinue
    }

    if ($__logger) {
        $__logger.Info("AilandSessionImporter: imported=$($result.Imported) unmatched=$($result.Unmatched) skipped=$($result.Skipped) total_secs=$($result.TotalSecs)")
    }
    return $result
}

function OnApplicationStarted {
    try {
        $null = Import-AilandGuardSessions
    } catch {
        if ($__logger) {
            $__logger.Error("AilandSessionImporter startup failed: $($_.Exception.Message)")
        }
    }
}

function GetMainMenuItems {
    param($getMainMenuItemsArgs)

    $menuItem = New-Object Playnite.SDK.Plugins.ScriptMainMenuItem
    $menuItem.MenuSection = '@Ailand Guard'
    $menuItem.Description = 'Importar sesiones de Ailand Guard'
    $menuItem.FunctionName = 'Invoke-ManualAilandImport'
    return @($menuItem)
}

function Invoke-ManualAilandImport {
    $res = Import-AilandGuardSessions
    if (-not [string]::IsNullOrWhiteSpace($res.Error)) {
        $PlayniteApi.Dialogs.ShowMessage("Error al importar sesiones: $($res.Error)", 'Ailand Guard')
        return
    }
    $mins = [math]::Round(($res.TotalSecs / 60.0), 1)
    $msg = "Importadas: $($res.Imported) ($mins min) | Sin coincidencia: $($res.Unmatched) | Omitidas: $($res.Skipped)"
    $PlayniteApi.Dialogs.ShowMessage($msg, 'Ailand Guard')
}
