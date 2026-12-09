$ErrorActionPreference='Stop'
$root=(Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
New-Item -ItemType Directory -Force runtime,reports | Out-Null
$source=(Resolve-Path 'target/release/shweather.exe').Path
$bin=Join-Path $root 'runtime/shweather.exe'
# Verify the built binary before switching the collector.
$stage=Join-Path $root 'runtime/shweather.new.exe'
Copy-Item -LiteralPath $source -Destination $stage -Force
$hash=(Get-FileHash $source).Hash
if ((Get-FileHash $stage).Hash -ne $hash){throw '发布文件校验失败'}
$guard=Join-Path $root 'runtime/deploying'
New-Item -ItemType File -Force $guard | Out-Null
try {
  foreach($name in @('shweather.exe','collector-bootstrap.exe')){
    Get-CimInstance Win32_Process -Filter "Name='$name'" | Where-Object {$_.ExecutablePath -eq (Join-Path $root "runtime/$name")} | ForEach-Object { Stop-Process -Id $_.ProcessId -Force; Wait-Process -Id $_.ProcessId -Timeout 8 -ErrorAction SilentlyContinue }
  }
  Move-Item -Force -LiteralPath $stage -Destination $bin
  Start-Process -FilePath $bin -ArgumentList 'serve' -WorkingDirectory $root -WindowStyle Hidden -RedirectStandardOutput (Join-Path $root 'runtime/service.out') -RedirectStandardError (Join-Path $root 'runtime/service.err')
} finally {Remove-Item -LiteralPath $guard -ErrorAction SilentlyContinue}

