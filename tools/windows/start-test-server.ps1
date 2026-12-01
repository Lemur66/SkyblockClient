# Sets up and starts Mojang's official Minecraft 26.3 server on this PC, in
# offline mode, for testing SkyblockClient without a Microsoft sign-in.
#
# Everything goes into a "test-server" folder next to this script's parent
# folder: Mojang's server.jar (downloaded from Mojang and checked against the
# hash Mojang publishes) and a Java 25 runtime (Eclipse Temurin, from
# Adoptium). Nothing outside that folder is changed.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$ServerUrl  = 'https://piston-data.mojang.com/v1/objects/33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c/server.jar'
$ServerSha1 = '33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c'
$JavaUrl    = 'https://api.adoptium.net/v3/binary/latest/25/ga/windows/x64/jre/hotspot/normal/eclipse'

$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$Dir = Join-Path $Root 'test-server'
New-Item -ItemType Directory -Force -Path $Dir | Out-Null
Set-Location $Dir

function Get-File($Url, $Path) {
    $tmp = "$Path.part"
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $tmp
    Move-Item -Force $tmp $Path
}

# 1. Java 25.
$JavaDir = Join-Path $Dir 'java'
$Java = Get-ChildItem -Path $JavaDir -Recurse -Filter 'java.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $Java) {
    Write-Host 'Downloading Java 25 (Eclipse Temurin, about 50 MB)...'
    $zip = Join-Path $Dir 'java.zip'
    Get-File $JavaUrl $zip
    Expand-Archive -Force -Path $zip -DestinationPath $JavaDir
    Remove-Item $zip
    $Java = Get-ChildItem -Path $JavaDir -Recurse -Filter 'java.exe' | Select-Object -First 1
    if (-not $Java) { throw 'The Java download did not contain java.exe' }
}

# 2. Mojang's server, checked against Mojang's published SHA-1.
$Jar = Join-Path $Dir 'server.jar'
$ok = (Test-Path $Jar) -and ((Get-FileHash -Algorithm SHA1 $Jar).Hash -eq $ServerSha1)
if (-not $ok) {
    Write-Host 'Downloading the Minecraft 26.3 server from Mojang (about 60 MB)...'
    Get-File $ServerUrl $Jar
    if ((Get-FileHash -Algorithm SHA1 $Jar).Hash -ne $ServerSha1) {
        Remove-Item $Jar
        throw 'server.jar does not match the hash Mojang publishes; not running it'
    }
}

# 3. Mojang's EULA: the server will not start until it is accepted.
$Eula = Join-Path $Dir 'eula.txt'
if (-not ((Test-Path $Eula) -and (Select-String -Quiet -Path $Eula -Pattern '^eula=true'))) {
    Write-Host ''
    Write-Host "Running Mojang's server needs you to accept the Minecraft EULA:"
    Write-Host '  https://aka.ms/MinecraftEULA'
    $answer = Read-Host 'Type yes to accept it'
    if ($answer -ne 'yes') { throw 'EULA not accepted; the server was not started' }
    Set-Content -Encoding ASCII -Path $Eula -Value 'eula=true'
}

# 4. Settings, written once (edit test-server\server.properties to change them).
#    online-mode=false: no Microsoft sign-in needed. server-ip=127.0.0.1 keeps
#    it reachable from this PC only.
#    white-list=false: new 26.3 servers turn the whitelist on by default.
#    allow-flight=false: the server checks our movement like Hypixel would.
$Props = Join-Path $Dir 'server.properties'
if (-not (Test-Path $Props)) {
    Set-Content -Encoding ASCII -Path $Props -Value @(
        'online-mode=false',
        'enforce-secure-profile=false',
        'white-list=false',
        'allow-flight=false',
        'view-distance=8',
        'simulation-distance=8',
        'difficulty=peaceful',
        'gamemode=survival',
        'spawn-protection=0',
        'server-ip=127.0.0.1',
        'server-port=25565',
        'motd=SkyblockClient test server'
    )
}

Write-Host ''
Write-Host 'Starting the test server. When it says "Done", run "Play offline.bat".'
Write-Host 'Type commands here (no slash), for example:  op Tester   gamemode creative Tester'
Write-Host 'Type  stop  to shut it down.'
Write-Host ''
& $Java.FullName -Xms1G -Xmx2G -jar $Jar nogui
