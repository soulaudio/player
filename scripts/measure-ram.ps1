# Measure a running process's real RAM footprint: CPU-side Private Working Set + Commit,
# and GPU Dedicated/Shared (the counters that actually catch a wgpu texture leak; Task
# Manager's single "Memory" number hides GPU and lumps shared pages).
#   .\measure-ram.ps1 -Name soul-audio-player
#   .\measure-ram.ps1 -ProcessId 1234
# (Do NOT name the param -Pid: $Pid is a read-only PowerShell automatic variable.)
param(
  [string]$Name = "soul-audio-player",
  [int]$ProcessId = 0
)

$proc = if ($ProcessId -gt 0) { Get-Process -Id $ProcessId -ErrorAction SilentlyContinue }
        else { Get-Process -Name $Name -ErrorAction SilentlyContinue | Sort-Object WS -Descending | Select-Object -First 1 }
if ($null -eq $proc) { Write-Output "process not found: $Name"; exit 1 }
$procId = $proc.Id

# CPU-side: Working Set (total, shared+private) and Private Working Set (the honest
# per-process cost), plus Commit (Private Bytes). Private WS comes from the perf counter;
# the Process object's WorkingSet64 includes shareable pages.
$ws   = [math]::Round($proc.WorkingSet64 / 1MB, 1)
$priv = [math]::Round($proc.PrivateMemorySize64 / 1MB, 1)   # commit / private bytes
$instance = (Get-Counter "\Process(*)\ID Process" -ErrorAction SilentlyContinue).CounterSamples |
            Where-Object { $_.CookedValue -eq $procId } | ForEach-Object { ($_.Path -split '\(|\)')[1] } | Select-Object -First 1
$privWs = $null
if ($instance) {
  try { $privWs = [math]::Round((Get-Counter "\Process($instance)\Working Set - Private").CounterSamples[0].CookedValue / 1MB, 1) } catch {}
}

# GPU-side: sum Dedicated (device-local, VRAM) and Local/Shared usage across this pid's
# GPU Process Memory instances (one per adapter/segment). This is where a texture-atlas
# or cover-cache GPU leak shows up, invisible to the CPU numbers above.
$gpuDed = 0.0; $gpuShared = 0.0
try {
  $ded = (Get-Counter "\GPU Process Memory(pid_${procId}*)\Dedicated Usage" -ErrorAction Stop).CounterSamples
  foreach ($s in $ded) { $gpuDed += $s.CookedValue }
  $loc = (Get-Counter "\GPU Process Memory(pid_${procId}*)\Local Usage" -ErrorAction SilentlyContinue).CounterSamples
  foreach ($s in $loc) { $gpuShared += $s.CookedValue }
} catch {}
$gpuDed = [math]::Round($gpuDed / 1MB, 1)
$gpuShared = [math]::Round($gpuShared / 1MB, 1)

Write-Output "pid=$procId  name=$($proc.ProcessName)"
Write-Output "CPU  WorkingSet=${ws}MB  PrivateWS=$(if($privWs){"$privWs"}else{'n/a'})MB  Commit(PrivateBytes)=${priv}MB"
Write-Output "GPU  Dedicated=${gpuDed}MB  Local/Shared=${gpuShared}MB"
Write-Output "SUMMARY private-footprint ~= PrivateWS + GPU-Dedicated = $(if($privWs){[math]::Round($privWs + $gpuDed,1)}else{'n/a'})MB"
