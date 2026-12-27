# Builds the mod on Windows with what a Prism Launcher instance of Minecraft 1.21.11 with Fabric already has: no Gradle, no downloads.
# Start that instance once first (Fabric then leaves the renamed game jar it needs in .fabric). ..\dist\svcraft.exe and .sha256 come from build-exe.sh.
param([Parameter(Mandatory)][string]$Instance, [string]$Prism="$env:APPDATA\PrismLauncher", [string]$Loader='0.19.3', [string]$InstallTo='')
$ErrorActionPreference='Stop'
$h=$PSScriptRoot; $b="$h\build"; $mc="$Prism\instances\$Instance\minecraft"; $dist="$h\..\dist"
$jdk=(gci "$Prism\java" -Recurse -Filter javac.exe | select -First 1).DirectoryName; if(-not $jdk){ $jdk=(Get-Command javac).Source | Split-Path }
if(Test-Path $b){ Remove-Item $b -Recurse -Force }; New-Item "$b\api","$b\classes","$b\res\svcraft" -ItemType Directory | Out-Null
Add-Type -A System.IO.Compression.FileSystem
function Take($jar,$pattern){ $z=[IO.Compression.ZipFile]::OpenRead($jar); foreach($e in $z.Entries){ if($e.FullName -match $pattern){ [IO.Compression.ZipFileExtensions]::ExtractToFile($e,"$b\api\$($e.Name)") } }; $z.Dispose() }
$ld=(gci "$Prism\libraries" -Recurse -Filter "fabric-loader-$Loader.jar" | select -First 1).FullName
Take (gci -LiteralPath "$mc\mods" -Filter 'fabric-api-0*.jar' | select -First 1).FullName '^META-INF/jars/fabric-(api-base|lifecycle-events-v1|key-binding-api-v1)-.*\.jar$'
Take $ld '^META-INF/jars/mixinextras.*\.jar$'
$cp=@((gci -LiteralPath "$mc\.fabric\remappedJars" -Recurse -Filter client-intermediary.jar | select -First 1).FullName,$ld)
$cp+=gci "$b\api\*.jar" | % FullName
$cp+=foreach($q in (gc -LiteralPath "$mc\..\mmc-pack.json" -Raw | ConvertFrom-Json).components){ foreach($l in (gc "$Prism\meta\$($q.uid)\$($q.version).json" -Raw | ConvertFrom-Json).libraries){ $p=$l.name -split ':'; if($p.Count -eq 3){ $j="$Prism\libraries\$($p[0] -replace '\.','\')\$($p[1])\$($p[2])\$($p[1])-$($p[2]).jar"; if(Test-Path $j){$j} } } }
$cp+=gci "$Prism\libraries" -Recurse -Filter 'sponge-mixin-0.1*.jar' | % FullName
$ErrorActionPreference='Continue'
& "$jdk\javac.exe" --release 21 -proc:none -nowarn -g:none -encoding UTF-8 -cp ($cp -join ';') -d "$b\classes" (gci "$h\src\*.java" -Recurse | % FullName)
if($LASTEXITCODE){ "COMPILE FAILED"; exit 1 }
Copy-Item "$h\res\*" "$b\res" -Recurse
Copy-Item "$dist\svcraft.exe","$dist\svcraft.exe.sha256" "$b\res\svcraft"
foreach($f in 'LICENSE','LICENSE-EXCEPTION','THIRD_PARTY_LICENSES.txt'){ if(Test-Path "$h\..\$f"){ Copy-Item "$h\..\$f" "$b\res\svcraft" } }
$v=(gc "$h\res\fabric.mod.json" -Raw | ConvertFrom-Json).version; $jar="$dist\svcraft-$v.jar"
& "$jdk\jar.exe" --create --file $jar -C "$b\classes" . -C "$b\res" .
if($InstallTo){ gci -LiteralPath "$Prism\instances\$InstallTo\minecraft\mods" | ? Name -match '^(svcraft-|svbridge)' | Remove-Item; Copy-Item $jar "$Prism\instances\$InstallTo\minecraft\mods" }
"built $jar"
