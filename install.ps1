# Installs the latest Pulse Remote release (pulse-agent and pulse-hub) on 64-bit Windows.
#   irm https://raw.githubusercontent.com/DEMON-dev911/pulse-remote/main/install.ps1 | iex
# Wrapped in a script block so that `iex` does not leak variables, and nothing calls `exit`.
& {
    $ErrorActionPreference = "Stop"
    $ProgressPreference = "SilentlyContinue"
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $base = if ($env:PULSE_BASE_URL) { $env:PULSE_BASE_URL } else { "https://github.com/DEMON-dev911/pulse-remote/releases/latest/download" }
    $bin = Join-Path $env:LOCALAPPDATA "PulseRemote\bin"
    $file = "pulse-remote-x86_64-pc-windows-msvc.zip"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
    New-Item -ItemType Directory $tmp | Out-Null
    try {
        Write-Host "Downloading $file..."
        Invoke-WebRequest "$base/$file" -OutFile "$tmp\$file" -UseBasicParsing
        Invoke-WebRequest "$base/$file.sha256" -OutFile "$tmp\$file.sha256" -UseBasicParsing
        $expected = ((Get-Content "$tmp\$file.sha256" -Raw).Trim() -split "\s+")[0]
        if ((Get-FileHash "$tmp\$file" -Algorithm SHA256).Hash -ne $expected) { throw "Checksum mismatch, nothing installed." }
        New-Item -ItemType Directory $bin -Force | Out-Null
        try { Expand-Archive "$tmp\$file" -DestinationPath $bin -Force }
        catch { throw "Could not replace the programs. Run 'pulse-agent stop', close pulse-hub and try again. $_" }
    }
    finally { Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue }

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (($userPath -split ";") -notcontains $bin) {
        [Environment]::SetEnvironmentVariable("Path", (@($userPath, $bin) | Where-Object { $_ }) -join ";", "User")
    }
    if (($env:Path -split ";") -notcontains $bin) { $env:Path += ";$bin" }

    Write-Host "Installed pulse-agent and pulse-hub to $bin"
    Write-Host "Main laptop:        pulse-hub start"
    Write-Host "Laptop to control:  pulse-agent pair --hub ws://<HOST_IP>:8080 --token <CODE>"
}
