# Builds dist\double-screen-windows.zip: the release exe plus a short README.
# Run from the repo root in PowerShell (not Git Bash).

cargo build --release
if ($LASTEXITCODE -ne 0) { exit 1 }
$out = 'dist\double-screen'
Remove-Item -Recurse -Force dist -ErrorAction SilentlyContinue
New-Item -ItemType Directory $out | Out-Null
Copy-Item target\release\double-screen.exe $out
Copy-Item README.md $out
Compress-Archive -Path "$out\*" -DestinationPath dist\double-screen-windows.zip
Write-Host 'dist\double-screen-windows.zip'
