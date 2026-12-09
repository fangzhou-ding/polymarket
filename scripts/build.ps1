param([ValidateSet('build','test','check','fmt','fetch')] [string]$Action='build')
$ErrorActionPreference='Stop'
Set-Location (Join-Path $PSScriptRoot '..')
if (Test-Path '.tools/cargo/bin/cargo.exe') {
  $env:CARGO_HOME=(Resolve-Path '.tools/cargo').Path
  $env:RUSTUP_HOME=(Resolve-Path '.tools/rustup').Path
  $compiler=Get-Item '.tools/mingw64/bin/gcc.exe'
  $env:PATH="$env:CARGO_HOME\bin;$($compiler.DirectoryName);$env:PATH"
  $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$compiler.FullName
  $env:CC_x86_64_pc_windows_gnu=$compiler.FullName
  $env:AR_x86_64_pc_windows_gnu=Join-Path $compiler.DirectoryName 'ar.exe'
}
if ($Action -eq 'build') { cargo build --release } else { cargo $Action }
exit $LASTEXITCODE

