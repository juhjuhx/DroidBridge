@echo off
setlocal
if exist "%~dp0DropBridge.exe" (
  start "" "%~dp0DropBridge.exe"
  exit /b 0
)
set "BIN=%~dp0bridge-daemon.exe"
if not exist "%BIN%" exit /b 1
powershell.exe -NoProfile -Command "$u=Join-Path $env:APPDATA 'DropBridge\runtime\management-url.txt'; function Ready { if(!(Test-Path $u)){return $false}; $script:url=(Get-Content -LiteralPath $u -Raw).Trim(); if($url -notmatch '^http://127\.0\.0\.1:([0-9]{1,5})/#token=([a-fA-F0-9]{32})$'){return $false}; try { (Invoke-WebRequest -UseBasicParsing -TimeoutSec 1 -Uri ('http://127.0.0.1:'+$Matches[1]+'/api/ready') -Headers @{'X-DropBridge-Token'=$Matches[2]}).StatusCode -eq 200 } catch { $false } }; if(Ready){Start-Process $url; exit}; Remove-Item -LiteralPath $u -ErrorAction SilentlyContinue; $p=Start-Process -FilePath $env:BIN -ArgumentList 'serve --port 0' -PassThru; for($i=0;$i -lt 100;$i++){if($p.HasExited){break}; if(Ready){Start-Process $url; exit}; Start-Sleep -Milliseconds 150}; Write-Error 'DropBridge did not become ready'; exit 1"
