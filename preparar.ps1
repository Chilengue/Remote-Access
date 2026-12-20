# Executar uma vez antes do primeiro `cargo build` (nao precisa de administrador).
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$bin = Join-Path (rustc --print sysroot) 'lib\rustlib\x86_64-pc-windows-gnu\bin'
New-Item -ItemType Directory -Force .tools, .cargo | Out-Null
# O llvm-ar comporta-se como dlltool quando tem esse nome.
Copy-Item "$bin\llvm-ar.exe" .tools\dlltool.exe -Force
Copy-Item "$bin\*.dll" .tools -Force
$dlltool = "$PSScriptRoot\.tools\dlltool.exe".Replace('\', '/')
# O linker GNU incluido junta mal as importacoes geradas pelo LLVM; o rust-lld nao.
$text = "# Gerado por preparar.ps1`n[target.x86_64-pc-windows-gnu]`nlinker = `"rust-lld`"`nrustflags = [`"-Clinker-flavor=ld.lld`", `"-Cdlltool=$dlltool`"]`n"
[IO.File]::WriteAllText("$PSScriptRoot\.cargo\config.toml", $text)
Write-Host 'Pronto. Agora: cargo build --release'
