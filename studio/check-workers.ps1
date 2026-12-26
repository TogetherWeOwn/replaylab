param(
    [string]$Package = (Split-Path -Parent $PSScriptRoot),
    [ValidateNotNullOrEmpty()][string]$DeadheadView
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$engine = (Get-Item -LiteralPath (Join-Path $Package 'replaylab.exe')).FullName
$studio = (Get-Item -LiteralPath (Join-Path $Package 'replaylab-annotate.exe')).FullName
if ($PSBoundParameters.ContainsKey('DeadheadView')) {
    $view = Get-Item -LiteralPath $DeadheadView
    $bounds = & $studio studio event-proof $view.FullName deadhead
    if ($LASTEXITCODE -ne 0) { throw 'Studio rejected the retained Deadhead measurement.' }
    $box = $bounds | ConvertFrom-Json
    $row = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $view.FullName 'result.json') | ConvertFrom-Json
    $batch = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $view.Parent.FullName 'summary.json') | ConvertFrom-Json
    $summary = @($batch.views | Where-Object { $_.view -eq $row.view })
    $planFile = Join-Path $view.Parent.FullName 'event-plan.json'
    $plan = Get-Content -Raw -Encoding UTF8 -LiteralPath $planFile | ConvertFrom-Json
    $queue = (Get-FileHash -LiteralPath $planFile -Algorithm SHA256).Hash
    if ($row.status -cne 'proposal' -or $row.class -cne 'deadhead' -or
        $view.Name -cne ('view-{0:D6}' -f $row.view) -or $summary.Count -ne 1 -or
        $plan.options.kind -cne 'deadhead' -or $row.view -ge $plan.rows.Count -or
        $row.queue -ne $queue -or $row.receipt.evidence.queue -ne $queue -or
        $row.match -ne $plan.match_id -or $row.receipt.match_id -ne $plan.match_id -or
        $row.tick -ne $row.receipt.requested.tick -or $plan.demo -ne $row.receipt.demo_sha256 -or
        $batch.demo -ne $plan.demo -or $batch.matches.Count -ne 1 -or $batch.matches[0] -ne $plan.match_id -or
        ($plan.rows[$row.view] | ConvertTo-Json -Compress -Depth 64) -cne ($row.receipt.requested | ConvertTo-Json -Compress -Depth 64) -or
        ($summary[0] | ConvertTo-Json -Compress -Depth 64) -cne ($row | ConvertTo-Json -Compress -Depth 64) -or
        $box.Count -ne 4 -or ($box -join ',') -cne ($row.receipt.measurement.bbox -join ',')) {
        throw 'Deadhead results disagree with the batch or restored rectangle.'
    }
    Write-Host "Verified Deadhead in $($view.FullName). Half-open bounds [$($box -join ', ')]."
    return
}

$root = Join-Path ([IO.Path]::GetTempPath()) ('ReplayLab commands ' + [guid]::NewGuid().ToString('N'))

function Test-ReplayLabCommand {
    param([string]$Arguments, [string]$Expected, [int]$ExitCode = 1)
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $engine
    $start.Arguments = $Arguments
    $start.WorkingDirectory = $root
    $start.EnvironmentVariables['REPLAYLAB_HOME'] = $root
    $start.EnvironmentVariables['STEAM_ROOT'] = $root
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardError = $true
    $start.RedirectStandardOutput = $true
    $child = [Diagnostics.Process]::Start($start)
    try {
        $stdout = $child.StandardOutput.ReadToEndAsync()
        $stderr = $child.StandardError.ReadToEndAsync()
        if (!$child.WaitForExit(30000)) {
            $child.Kill()
            throw "Timed out checking $Arguments"
        }
        if ($child.ExitCode -ne $ExitCode -or !$stderr.Result.Contains($Expected) -or $stdout.Result.Trim()) {
            throw "$Arguments returned $($child.ExitCode). Expected '$Expected'. $($stderr.Result) $($stdout.Result)"
        }
    } finally {
        $child.Dispose()
    }
}

$client = 'client-batch batch --plan plan --views 36 --no-spectator-glow'
$event = 'event-batch index events --match-id 160831926 --start 1 --stop 50000 --limit 8'
$orb = "$event --kind orb"
$head = "$event --kind deadhead"
$troopers = '--render-classes trooper_medic_sapphire,trooper_ranged_sapphire'
$pair = '--render-classes soul_ready,deadhead'
$catalog = '--render-class-file "all choices.json"'
$emptyLibrary = 'Deadlock not installed in a registered Steam library'
$missing = 'Event target is missing from render selection'
$invalid = 'Unknown or repeated render class'

$null = New-Item -ItemType Directory -Path $root
try {
    Test-ReplayLabCommand "$client $troopers" $emptyLibrary
    Test-ReplayLabCommand "$client $troopers --share-scene" $emptyLibrary
    Test-ReplayLabCommand "$head $pair" $emptyLibrary
    Test-ReplayLabCommand "$orb $pair" $emptyLibrary
    Test-ReplayLabCommand "$orb --before --render-classes soul_closed" $emptyLibrary
    Test-ReplayLabCommand "$orb --subclass 494398941 --plan-only $pair" $emptyLibrary
    Test-ReplayLabCommand "$orb --before $pair" $missing
    Test-ReplayLabCommand "$orb --render-classes soul_closed" $missing
    Test-ReplayLabCommand "$head --render-classes soul_ready" $missing
    Test-ReplayLabCommand "$head --before $pair" 'Use --before and --subclass only for an orb capture'
    Test-ReplayLabCommand "$client --render-classes hero_6,hero_6" $invalid
    Test-ReplayLabCommand "$head --render-classes deadhead,unknown_actor" $invalid
    Test-ReplayLabCommand 'client-batch batch --resume --render-classes hero_6' '--render-classes' 2
    Test-ReplayLabCommand "client-batch batch --plan plan --views 36 $troopers" '--no-spectator-glow' 2

    $all = & $studio studio states --preset everything | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $all.classes.Count -ne 18079 -or
        $all.classes -cnotcontains 'deadhead' -or $all.classes -cnotcontains 'soul_closed' -or
        $all.classes -cnotcontains 'soul_ready' -or $all.classes -cnotcontains 'hero_6') {
        throw 'Expected the complete 18079-class catalog for client 6965.'
    }
    $json = ConvertTo-Json -InputObject $all.classes -Compress
    $file = Join-Path $root 'all choices.json'
    [IO.File]::WriteAllText($file, $json, [Text.UTF8Encoding]::new($false))
    Test-ReplayLabCommand "$client $catalog" $emptyLibrary
    Test-ReplayLabCommand "$client $catalog --share-scene --extra-targets walker,guardian_amber" $emptyLibrary
    Test-ReplayLabCommand "$head $catalog" $emptyLibrary
    Test-ReplayLabCommand "$orb $catalog" $emptyLibrary
    Test-ReplayLabCommand "$orb --before $catalog" $emptyLibrary
    Test-ReplayLabCommand "$client $catalog $troopers" '--render-class-file' 2
    Test-ReplayLabCommand "$head $catalog $pair" '--render-class-file' 2
    Test-ReplayLabCommand 'client-batch batch --resume --render-class-file "all choices.json"' '--render-class-file' 2
    [IO.File]::WriteAllText($file, '["deadhead","deadhead"]')
    Test-ReplayLabCommand "$head $catalog" $invalid
    [IO.File]::WriteAllText($file, '["hero_6","unknown_actor"]')
    Test-ReplayLabCommand "$client $catalog" $invalid
    [IO.File]::WriteAllText($file, '["soul_ready"]')
    Test-ReplayLabCommand "$orb --before $catalog" $missing
    [IO.File]::WriteAllText($file, '[]')
    Test-ReplayLabCommand "$client $catalog" 'Empty render selection'
    Test-ReplayLabCommand "$head $catalog" 'Empty render selection'
    if ((Test-Path -LiteralPath (Join-Path $root 'batch')) -or (Test-Path -LiteralPath (Join-Path $root 'events'))) {
        throw 'A command created a capture folder.'
    }
    Write-Host "Both packaged commands passed. Checked inline classes, orb phases and all $($all.classes.Count) keys by file."
} finally {
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
