# 在 Windows PowerShell 5.1 或 PowerShell 7 執行。預設 EXE 與腳本在同一目錄。
param([string]$Executable = (Join-Path $PSScriptRoot 'DropBridge.exe'))
if ($env:OS -ne 'Windows_NT') { throw '需要 Windows 主機。' }
$ErrorActionPreference = 'Stop'
$image = (Resolve-Path -LiteralPath $Executable).Path
$profileRoot = Join-Path ([IO.Path]::GetTempPath()) ("DropBridge 測試 " + [guid]::NewGuid())
$descriptor = Join-Path $profileRoot 'DropBridge/runtime/management-url.txt'
$clients = @()
$report = Join-Path (Get-Location) ("DropBridge-Windows-" + [guid]::NewGuid() + ".json")
$evidence = [ordered]@{
    windows = [Environment]::OSVersion.VersionString
    architecture = (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Architecture)
    exeSha256 = (Get-FileHash -LiteralPath $image -Algorithm SHA256).Hash
    networkProfiles = @(Get-NetConnectionProfile | Select-Object InterfaceAlias,NetworkCategory,IPv4Connectivity)
    rounds = @()
    launchOutcome = 'INCOMPLETE'
    outboundTransferOutcome = 'NOT_RUN'
    returnTransferOutcome = 'NOT_RUN'
    cacheOutcome = 'INCOMPLETE'
    shutdownOutcome = 'INCOMPLETE'
}
function Get-LocalResponse([string]$Uri, [string]$Method, [string]$Token) {
    $request = [Net.HttpWebRequest]::Create($Uri)
    $request.Proxy = $null
    $request.AllowAutoRedirect = $false
    $request.Timeout = 4000
    $request.Method = $Method
    $request.Headers['X-DropBridge-Token'] = $Token
    if ($Method -eq 'POST') { $request.ContentLength = 0 }
    $response = $request.GetResponse()
    try {
        $reader = [IO.StreamReader]::new($response.GetResponseStream())
        try { return $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally { $response.Dispose() }
}
New-Item -ItemType Directory -Path $profileRoot | Out-Null
try {
    foreach ($round in 1..3) {
        $info = [Diagnostics.ProcessStartInfo]::new($image)
        $info.UseShellExecute = $false
        $info.EnvironmentVariables['APPDATA'] = $profileRoot
        $launcher = [Diagnostics.Process]::Start($info)
        $clients += $launcher
        $deadline = [DateTime]::UtcNow.AddSeconds(25)
        $ready = $false
        while ([DateTime]::UtcNow -lt $deadline) {
            if ($launcher.HasExited) { throw "啟動器提前結束，exit=$($launcher.ExitCode)" }
            if (Test-Path -LiteralPath $descriptor) {
                $value = [IO.File]::ReadAllText($descriptor)
                if ($value -cmatch '^http://127\.0\.0\.1:([0-9]{1,5})/#token=([a-fA-F0-9]{32})$') {
                    $root = "http://127.0.0.1:$($Matches[1])"
                    $token = $Matches[2]
                    try {
                        $null = Get-LocalResponse "$root/api/ready" GET $token
                        $ready = $true
                        break
                    } catch {}
                }
            }
            Start-Sleep -Milliseconds 150
        }
        if (!$ready) { throw '管理服務超時，請檢查 Windows 事件檢視器及啟動對話框。' }
        $cache = @(Get-ChildItem -LiteralPath (Join-Path $profileRoot 'DropBridge/bin') -Filter 'bridge-daemon-*.exe')
        if ($cache.Count -ne 1) { throw '隔離帳戶的 daemon 快取數量異常。' }
        $digest = (Get-FileHash -LiteralPath $cache[0].FullName -Algorithm SHA256).Hash
        if ($cache[0].BaseName -ne "bridge-daemon-$digest") { throw '快取內容 SHA256 與檔名不符。' }
        if ($round -eq 2 -and $cache[0].LastWriteTimeUtc -ne $firstWrite) { throw '有效快取在重啟時被覆寫。' }
        $status = Get-LocalResponse "$root/api/status" GET $token | ConvertFrom-Json
        $listener = @(Get-NetTCPConnection -State Listen -LocalPort ([uri]$root).Port)
        if ($listener.Count -ne 1 -or $listener[0].LocalAddress -ne '127.0.0.1') { throw '管理 listener 位址異常。' }
        $ownerPath = (Get-Process -Id $listener[0].OwningProcess -ErrorAction Stop).Path
        if ($ownerPath -ne $cache[0].FullName) { throw '管理 listener 的程序與驗證過的 daemon 路徑不同。' }
        $record = [ordered]@{
            round = $round
            utc = [datetime]::UtcNow.ToString('o')
            revision = $status.revision
            managementPort = ([uri]$root).Port
            localSendPort = $status.localSendPort
            interfaces = $status.interfaces
            daemonSha256 = $digest
            cacheWriteUtc = $cache[0].LastWriteTimeUtc.ToString('o')
            stopped = $false
        }
        $evidence.rounds += $record
        if ($round -eq 3) { $evidence.launchOutcome = 'THREE_LAUNCHES_VERIFIED'; $evidence.cacheOutcome = 'EXTRACT_REUSE_REPAIR_VERIFIED' }
        if ($round -eq 1) {
            $fixture = Join-Path $profileRoot '跨設備測試.bin'
            $bytes = New-Object byte[] 65536
            $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
            try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
            [IO.File]::WriteAllBytes($fixture, $bytes)
            $record['fixtureSha256'] = (Get-FileHash -LiteralPath $fixture -Algorithm SHA256).Hash
            $scan = Get-LocalResponse "$root/api/scan" GET $token | ConvertFrom-Json
            $record['localSendAnnounced'] = $scan.announced
            Write-Host "用管理頁原生選檔選擇 $fixture，傳給實體對端。"
            $remoteHash = (Read-Host '輸入對端實際收到檔案的 SHA256，未測直接按 Enter').Trim()
            if ($remoteHash) {
                $record['outboundPeerSha256'] = $remoteHash
                $evidence.outboundTransferOutcome = if ($remoteHash -match '^[0-9a-fA-F]{64}$' -and $remoteHash -eq $record.fixtureSha256) { 'OPERATOR_PEER_HASH_MATCH' } else { 'HASH_MISMATCH' }
            }
            Write-Host '請在對端另選一個內容不同的測試檔，計算 SHA256，向此 Windows 傳送並同意接收。'
            $returnHash = (Read-Host '輸入對端第二個來源檔的 SHA256，未測直接按 Enter').Trim()
            if ($returnHash) {
                $record['returnPeerSourceSha256'] = $returnHash
                if ($returnHash -notmatch '^[0-9a-fA-F]{64}$' -or $returnHash -eq $record.fixtureSha256) {
                    $evidence.returnTransferOutcome = 'INVALID_INDEPENDENT_FIXTURE'
                } else {
                    $received = Join-Path $profileRoot 'DropBridge/received'
                    $matchesOnDisk = @(Get-ChildItem -LiteralPath $received -File |
                        Where-Object { $_.Name -notin @('consent-history.jsonl','consent-history.lock','dropbridge-settings.json') -and $_.Extension -ne '.part' } |
                        Get-FileHash -Algorithm SHA256 | Where-Object Hash -eq $returnHash)
                    $record['returnReceivedSha256'] = @($matchesOnDisk | ForEach-Object Hash)
                    $evidence.returnTransferOutcome = if ($matchesOnDisk.Count) { 'LOCAL_RECEIVED_HASH_MATCH' } else { 'NO_MATCH_OBSERVED' }
                }
            }
            $record['operatorObservation'] = Read-Host '記錄對端平台、協議與操作結果；請勿貼管理或邀請網址'
        }
        $null = Get-LocalResponse "$root/api/shutdown" POST $token
        if (!$launcher.WaitForExit(10000) -or $launcher.ExitCode -ne 0 -or (Test-Path $descriptor)) {
            throw '啟動器或管理服務未正常結束。'
        }
        if ($round -eq 1) { $firstWrite = $cache[0].LastWriteTimeUtc }
        if ($round -eq 2) { [IO.File]::AppendAllText($cache[0].FullName, 'QA') }
        $record.stopped = $true
        Write-Output "第 $round 次啟動、驗證、關閉成功"
    }
    $evidence.shutdownOutcome = 'THREE_SHUTDOWNS_VERIFIED'
} finally {
    foreach ($client in $clients) {
        if (!$client.HasExited) { taskkill.exe /PID $client.Id /T /F | Out-Null; $client.WaitForExit(5000) | Out-Null }
        $client.Dispose()
    }
    $evidence | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $report -Encoding UTF8
    Write-Output "測試記錄 $report"
    Remove-Item -LiteralPath $profileRoot -Recurse -Force
}
