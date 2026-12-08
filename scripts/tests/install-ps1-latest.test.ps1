#Requires -Version 5.1
<# install.ps1 resolves "latest" from the github.com releases/latest redirect,
read with one HEAD that does not follow it, and only then asks the GitHub API,
which answers 403 after 60 unauthenticated requests an hour per IP. A tag is
checked before it reaches a URL, both failing ends in a hint to set
CODEGRAPH_VERSION (not the raw 403), and a pinned version asks nothing. A
releases/latest that never answers is given up after 15 s for the API.

Each case runs the resolver exactly as install.ps1 ships it (the block between
its Resolve-CodeGraphVersion markers) in a child of this same PowerShell
(pwsh or Windows PowerShell 5.1), pointed at a loopback stand-in for
github.com and api.github.com that this script serves. No request leaves the
machine. Run: pwsh -NoProfile -File scripts/tests/install-ps1-latest.test.ps1
(or powershell.exe -NoProfile -ExecutionPolicy Bypass -File ...). #>
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$installer = Join-Path (Join-Path $root 'scripts') 'install.ps1'
$repo = 'sunerpy/codegraph-rust'
$hostExe = (Get-Process -Id $PID).Path
$script:pass = 0
$script:fail = 0

function Report([string]$Name, [string[]]$Problems, $Result) {
    if ($Problems.Count -eq 0) {
        Write-Output "PASS: $Name"
        $script:pass++
    } else {
        Write-Output "FAIL: $Name ($($Problems -join '; '))"
        if ($Result) {
            Write-Output "  exit: $($Result.Code)"
            Write-Output "  stdout: $($Result.Out)"
            foreach ($line in ($Result.Err -split "`n")) { if ($line.Trim()) { Write-Output "  stderr: $($line.TrimEnd())" } }
            foreach ($hit in $Result.Hits) { Write-Output "  request: $hit" }
        }
        $script:fail++
    }
}

$text = [IO.File]::ReadAllText($installer) -replace "`r`n", "`n"
$blockMatch = [regex]::Match($text, '(?s)\n# >>> Resolve-CodeGraphVersion\n(.*?)\n# <<< Resolve-CodeGraphVersion\n')
$block = if ($blockMatch.Success) { $blockMatch.Groups[1].Value } else { $null }

# The installer calls the resolver, and the API appears nowhere outside it.
$problems = @()
if (-not $block) {
    $problems += 'install.ps1 has no Resolve-CodeGraphVersion block'
} else {
    $outside = $text.Remove($blockMatch.Index, $blockMatch.Length)
    if ($outside -notmatch '(?m)^\$version = Resolve-CodeGraphVersion \$env:CODEGRAPH_VERSION \$Repo$') {
        $problems += 'install.ps1 does not set $version from Resolve-CodeGraphVersion'
    }
    if ($outside -match 'api\.github\.com|Invoke-RestMethod') { $problems += 'the API is asked outside the resolver' }
}
Report 'installer_uses_the_resolver' $problems $null

$listener = New-Object System.Net.Sockets.TcpListener ([System.Net.IPAddress]::Loopback), 0
$listener.Start()
$port = $listener.LocalEndpoint.Port
$base = "http://127.0.0.1:$port"
$work = Join-Path ([IO.Path]::GetTempPath()) ('cg-ps1-latest-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work -Force | Out-Null

# One HTTP/1.1 exchange on an accepted connection, answered from the case's
# mode and closed. Records "<METHOD> <path>". In a 'stall' case releases/latest
# is read and never answered: its connection stays open in $Exchange.Held, and
# the exchange records when it stalled and when the next request came.
function Send-Answer($Client, $Exchange, $Case) {
    $Hits = $Exchange.Hits
    $held = $false
    try {
        $Client.ReceiveTimeout = 5000
        $stream = $Client.GetStream()
        $reader = New-Object System.IO.StreamReader($stream, [Text.Encoding]::ASCII)
        $requestLine = $reader.ReadLine()
        while ($true) {
            $line = $reader.ReadLine()
            if ($null -eq $line -or $line -eq '') { break }
        }
        if (-not $requestLine) { return }
        $parts = $requestLine.Split(' ')
        $method = $parts[0]
        $path = $parts[1]
        $Hits.Add("$method $path")
        if ($null -ne $Exchange.StalledAt -and $null -eq $Exchange.NextAt) { $Exchange.NextAt = [DateTime]::UtcNow }
        if ($Case.Web -eq 'stall' -and $path -eq "/$repo/releases/latest") {
            $Exchange.StalledAt = [DateTime]::UtcNow
            $Exchange.Held.Add($Client)
            $held = $true
            return
        }
        $status = '404 Not Found'
        $headers = ''
        $body = ''
        if ($path -eq "/$repo/releases/latest") {
            switch ($Case.Web) {
                'redirect' { $status = '302 Found'; $headers = "Location: $base/$repo/releases/tag/$($Case.WebTag)`r`n" }
                'nolocation' { $status = '200 OK'; $headers = "Content-Type: text/html`r`n"; $body = '<html>latest</html>' }
                default { $status = '500 Internal Server Error' }
            }
        } elseif ($path -eq "/repos/$repo/releases/latest") {
            $headers = "Content-Type: application/json`r`n"
            if ($Case.Api -eq 'ok') {
                $status = '200 OK'
                $body = '{"url": "' + "$base/repos/$repo/releases/latest" + '", "tag_name": "' + $Case.ApiTag + '"}'
            } else {
                $status = '403 Forbidden'
                $body = '{"message": "API rate limit exceeded for 127.0.0.1."}'
            }
        } elseif ($path -like "/$repo/releases/tag/*") {
            $status = '200 OK'
            $headers = "Content-Type: text/html`r`n"
            $body = '<html>tag page</html>'
        }
        $payload = [Text.Encoding]::ASCII.GetBytes($body)
        $head = "HTTP/1.1 $status`r`n$($headers)Content-Length: $($payload.Length)`r`nConnection: close`r`n`r`n"
        $bytes = [Text.Encoding]::ASCII.GetBytes($head)
        $stream.Write($bytes, 0, $bytes.Length)
        if ($method -ne 'HEAD') { $stream.Write($payload, 0, $payload.Length) }
        $stream.Flush()
    } catch {
        $Hits.Add("stand-in error: $($_.Exception.Message)")
    } finally {
        if (-not $held) { $Client.Close() }
    }
}

function Format-Literal([string]$Value) { "'" + $Value.Replace("'", "''") + "'" }

# Runs the shipped resolver in a child PowerShell and serves its requests
# until it exits. Returns the exit code, stdout, stderr, the requests and, in a
# 'stall' case, the seconds from the stalled request to the next one.
function Invoke-Resolver($Case) {
    $exchange = @{
        Hits = (New-Object System.Collections.Generic.List[string])
        Held = (New-Object System.Collections.Generic.List[object])
        StalledAt = $null
        NextAt = $null
    }
    $file = Join-Path $work ($Case.Name + '.ps1')
    $lines = @(
        "`$ErrorActionPreference = 'Stop'",
        "`$ProgressPreference = 'SilentlyContinue'",
        $block,
        ('Resolve-CodeGraphVersion {0} {1} {2} {3}' -f (Format-Literal $Case.Pinned), (Format-Literal $repo), (Format-Literal $base), (Format-Literal $base))
    )
    [IO.File]::WriteAllText($file, ($lines -join "`n") + "`n")
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $hostExe
    $psi.Arguments = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`""
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($name in @('http_proxy', 'https_proxy', 'all_proxy', 'no_proxy', 'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY')) {
        if ($psi.EnvironmentVariables.ContainsKey($name)) { $psi.EnvironmentVariables.Remove($name) }
    }
    $process = [System.Diagnostics.Process]::Start($psi)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    $deadline = [DateTime]::UtcNow.AddSeconds(90)
    while (-not $process.HasExited) {
        if ($listener.Pending()) {
            Send-Answer $listener.AcceptTcpClient() $exchange $Case
        } elseif ([DateTime]::UtcNow -gt $deadline) {
            $process.Kill()
            $process.WaitForExit()
            $exchange.Hits.Add('timed out after 90 s')
            break
        } else {
            Start-Sleep -Milliseconds 10
        }
    }
    $process.WaitForExit()
    while ($listener.Pending()) { Send-Answer $listener.AcceptTcpClient() $exchange $Case }
    foreach ($client in $exchange.Held) { $client.Close() }
    $waited = $null
    if ($null -ne $exchange.StalledAt -and $null -ne $exchange.NextAt) {
        $waited = ($exchange.NextAt - $exchange.StalledAt).TotalSeconds
    }
    New-Object PSObject -Property @{
        Code = $process.ExitCode
        Out = $stdout.Result.Trim()
        Err = $stderr.Result
        Hits = @($exchange.Hits)
        Waited = $waited
    }
}

$latest = "HEAD /$repo/releases/latest"
$api = "GET /repos/$repo/releases/latest"
$cases = @(
    # The API is rate-limited; the redirect alone names the release.
    @{ Name = 'redirect_with_api_refusing'; Pinned = ''; Web = 'redirect'; WebTag = 'v9.9.9'; Api = 'limited'; ApiTag = ''; Want = '9.9.9'; Hits = @($latest) },
    # The redirect has no Location, or fails with a 500: the API answers.
    @{ Name = 'no_location_falls_back_to_api'; Pinned = ''; Web = 'nolocation'; WebTag = ''; Api = 'ok'; ApiTag = 'v9.9.8'; Want = '9.9.8'; Hits = @($latest, $api) },
    @{ Name = 'redirect_error_falls_back_to_api'; Pinned = ''; Web = 'error'; WebTag = ''; Api = 'ok'; ApiTag = 'v9.9.8'; Want = '9.9.8'; Hits = @($latest, $api) },
    # Neither answers: a hint to pin the version, not the API's 403.
    @{ Name = 'neither_answers'; Pinned = ''; Web = 'error'; WebTag = ''; Api = 'limited'; ApiTag = ''; Want = $null; Hits = @($latest, $api) },
    # A pinned version, with or without its v, asks nothing.
    @{ Name = 'pinned_with_v_asks_nothing'; Pinned = 'v1.6.2'; Web = 'error'; WebTag = ''; Api = 'limited'; ApiTag = ''; Want = '1.6.2'; Hits = @() },
    @{ Name = 'pinned_bare_asks_nothing'; Pinned = '1.6.2'; Web = 'error'; WebTag = ''; Api = 'limited'; ApiTag = ''; Want = '1.6.2'; Hits = @() },
    # A tag that is not a release version is never returned.
    @{ Name = 'malformed_tags_are_refused'; Pinned = ''; Web = 'redirect'; WebTag = 'v1;rm'; Api = 'ok'; ApiTag = 'v1;rm'; Want = $null; Hits = @($latest, $api) },
    # Nor is a tag that is a release version only past its start, or only up to
    # its suffix: from the API it stops with the hint...
    @{ Name = 'api_tag_with_a_path_before_it_is_refused'; Pinned = ''; Web = 'error'; WebTag = ''; Api = 'ok'; ApiTag = '../v9.9.9'; Want = $null; Hits = @($latest, $api) },
    @{ Name = 'api_tag_with_a_path_in_its_suffix_is_refused'; Pinned = ''; Web = 'error'; WebTag = ''; Api = 'ok'; ApiTag = 'v9.9.9-a/../b'; Want = $null; Hits = @($latest, $api) },
    # ...and from the redirect, whose tag stops at / ? # or a space, it counts as
    # no answer.
    @{ Name = 'redirect_tag_with_a_bad_start_falls_back_to_api'; Pinned = ''; Web = 'redirect'; WebTag = 'x;v9.9.9'; Api = 'limited'; ApiTag = ''; Want = $null; Hits = @($latest, $api) },
    @{ Name = 'redirect_tag_with_a_bad_suffix_falls_back_to_api'; Pinned = ''; Web = 'redirect'; WebTag = 'v9.9.9+a;b'; Api = 'limited'; ApiTag = ''; Want = $null; Hits = @($latest, $api) },
    # Nor is an API tag that ends in a newline (JSON "\n").
    @{ Name = 'api_tag_ending_in_a_newline_is_refused'; Pinned = ''; Web = 'error'; WebTag = ''; Api = 'ok'; ApiTag = 'v9.9.8\n'; Want = $null; Hits = @($latest, $api) },
    # A malformed tag from the redirect is not used; the API's valid one is.
    @{ Name = 'malformed_redirect_tag_falls_back_to_api'; Pinned = ''; Web = 'redirect'; WebTag = 'v9.9.9%2F..'; Api = 'ok'; ApiTag = 'v9.9.8'; Want = '9.9.8'; Hits = @($latest, $api) },
    # releases/latest never answers: the resolver gives up after 15 s and the
    # API answers.
    @{ Name = 'stalled_redirect_gives_up_after_15_s'; Pinned = ''; Web = 'stall'; WebTag = ''; Api = 'ok'; ApiTag = 'v9.9.8'; Want = '9.9.8'; Hits = @($latest, $api) }
)

try {
    foreach ($case in $cases) {
        $name = $case.Name
        if (-not $block) {
            Report $name @('install.ps1 has no Resolve-CodeGraphVersion block') $null
            continue
        }
        $result = Invoke-Resolver $case
        $problems = @()
        if ($null -eq $case.Want) {
            if ($result.Code -eq 0) { $problems += 'exit 0' }
            if ($result.Out) { $problems += 'printed a version' }
            if ($result.Err -notmatch 'CODEGRAPH_VERSION') { $problems += 'no CODEGRAPH_VERSION hint' }
            if (($result.Out + $result.Err) -match '\(403\)|403 \(Forbidden\)|Forbidden|rate limit') { $problems += 'raw API error in the output' }
        } else {
            if ($result.Code -ne 0) { $problems += "exit $($result.Code)" }
            if ($result.Out -cne $case.Want) { $problems += "resolved '$($result.Out)', want '$($case.Want)'" }
        }
        if (($result.Hits -join "`n") -cne ($case.Hits -join "`n")) {
            $problems += "requests [$($result.Hits -join ', ')], want [$($case.Hits -join ', ')]"
        }
        # The 15 s count from GetResponse; the stand-in's clock starts when it has
        # read the request and stops when the API request arrives, so 10 to 25 s
        # leaves room for a slow start on either side.
        if ($case.Web -eq 'stall') {
            if ($null -eq $result.Waited) {
                $problems += 'did not give up on the stalled releases/latest'
            } elseif ($result.Waited -lt 10 -or $result.Waited -ge 25) {
                $problems += ('gave up on the stalled releases/latest after {0:N1} s, want 15' -f $result.Waited)
            }
        }
        Report $name $problems $result
    }
} finally {
    $listener.Stop()
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

$engine = if ($PSVersionTable.PSEdition) { "$($PSVersionTable.PSEdition) $($PSVersionTable.PSVersion)" } else { "$($PSVersionTable.PSVersion)" }
Write-Output "ps1 latest-release harness ($engine): $($script:pass) passed, $($script:fail) failed"
if ($script:fail -ne 0) { exit 1 }
exit 0
