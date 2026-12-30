<#
  Music Overlayer installer. Made by ITX.

  Run this in PowerShell (no admin needed):

    irm https://raw.githubusercontent.com/itxxxx/Music-Overlayer/main/install.ps1 | iex

  It downloads the latest Music Overlayer release from GitHub (one .exe), installs it for the current user,
  offers to set up the music-only equalizer (VB-CABLE, a free virtual audio cable), and starts
  the app. Running it again updates Music Overlayer to the latest release.
#>

& {
  # Where releases are published. Change this if you fork the project.
  $Repo = 'itxxxx/Music-Overlayer'
  $AppName = 'Music Overlayer'

  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'  # Invoke-WebRequest is much faster without the progress bar
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

  function Write-Step([string]$Text) { Write-Host "==> $Text" -ForegroundColor Cyan }

  # VB-CABLE adds an output device named "CABLE Input".
  function Test-VirtualCable {
    $render = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\*\Properties'
    foreach ($properties in (Get-ItemProperty -Path $render -ErrorAction SilentlyContinue)) {
      if ([string]$properties.'{a45c254e-df1c-4efd-8020-67d146a850e0},2' -like 'CABLE Input*') { return $true }
    }
    return $null -ne (Get-ChildItem -Path (Join-Path $env:SystemRoot 'System32\drivers\vbaudio_cable*.sys') -ErrorAction SilentlyContinue | Select-Object -First 1)
  }

  if (-not [Environment]::Is64BitOperatingSystem) { throw "$AppName needs 64-bit Windows 10 or 11." }

  # 1. Latest release
  Write-Step "Looking up the latest $AppName release"
  try {
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ 'User-Agent' = 'music-overlayer-installer'; 'Accept' = 'application/vnd.github+json' }
  } catch {
    throw "Couldn't find a published release at https://github.com/$Repo/releases ($($_.Exception.Message))"
  }
  $asset = $release.assets | Where-Object { $_.name -match '^MusicOverlayer.*\.exe$' } | Select-Object -First 1
  if (-not $asset) { throw "The latest release ($($release.tag_name)) has no Music Overlayer .exe attached." }

  # 2. Download, then put it in place of the one there (per user, no admin)
  $folder = Join-Path $env:LOCALAPPDATA "Programs\$AppName Native"
  $exe = Join-Path $folder 'MusicOverlayer.exe'
  $download = Join-Path $env:TEMP $asset.name
  Write-Step "Downloading $AppName $($release.tag_name)"
  Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $download -UseBasicParsing

  if (Test-Path -LiteralPath $exe) {
    # Asked to quit, it gives players back their volume and device first.
    Start-Process -FilePath $exe -ArgumentList '--quit' -Wait
    for ($i = 0; $i -lt 40 -and (Get-Process | Where-Object { $_.Path -eq $exe }); $i++) { Start-Sleep -Milliseconds 250 }
    Get-Process | Where-Object { $_.Path -eq $exe } | Stop-Process -Force
  }
  Write-Step "Installing $AppName"
  $null = New-Item -ItemType Directory -Path $folder -Force
  Move-Item -LiteralPath $download -Destination $exe -Force

  # A Start menu shortcut, and an entry in Installed apps to remove it
  $shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) "$AppName.lnk"
  $shell = New-Object -ComObject WScript.Shell
  $link = $shell.CreateShortcut($shortcut)
  $link.TargetPath = $exe
  $link.WorkingDirectory = $folder
  $link.Save()
  $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MusicOverlayerNative'
  # Quoted for the command below: a name like O'Brien in the path stays one string.
  $qExe, $qFolder, $qShortcut = ($exe, $folder, $shortcut) | ForEach-Object { $_ -replace "'", "''" }
  $remove = "`$exe = '$qExe'; Start-Process -FilePath `$exe -ArgumentList '--quit' -Wait -ErrorAction SilentlyContinue; " +
    "for (`$i = 0; `$i -lt 40 -and (Get-Process | Where-Object { `$_.Path -eq `$exe }); `$i++) { Start-Sleep -Milliseconds 250 }; " +
    "Get-Process | Where-Object { `$_.Path -eq `$exe } | Stop-Process -Force; " +
    "Remove-Item -LiteralPath '$qFolder' -Recurse -Force; Remove-Item -LiteralPath '$qShortcut' -Force -ErrorAction SilentlyContinue; " +
    "Remove-Item -LiteralPath '$key' -Recurse -Force"
  $null = New-Item -Path $key -Force
  $values = @{
    DisplayName = $AppName
    DisplayVersion = ($release.tag_name -replace '^\D+', '')
    Publisher = 'ITX'
    DisplayIcon = $exe
    InstallLocation = $folder
    UninstallString = "powershell.exe -NoProfile -WindowStyle Hidden -Command `"$remove`""
  }
  foreach ($name in $values.Keys) { Set-ItemProperty -Path $key -Name $name -Value $values[$name] }
  Set-ItemProperty -Path $key -Name NoModify -Value 1 -Type DWord
  Set-ItemProperty -Path $key -Name NoRepair -Value 1 -Type DWord

  # 3. The music-only equalizer needs VB-CABLE
  $restartNeeded = $false
  if (Test-VirtualCable) {
    Write-Step 'VB-CABLE is already installed'
  } else {
    $answer = 'n'
    try {
      $answer = Read-Host 'Set up the music-only equalizer too? It installs VB-CABLE, a free virtual audio cable (needs admin permission and a restart) [Y/n]'
    } catch { }
    if ($answer -notmatch '^\s*(n|no)\s*$') {
      $folder = Join-Path $env:TEMP 'music-overlayer-vbcable'
      Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
      $null = New-Item -ItemType Directory -Path $folder
      try {
        Write-Step 'Downloading VB-CABLE from vb-audio.com'
        $zip = Join-Path $folder 'VBCABLE_Driver_Pack.zip'
        Invoke-WebRequest -Uri 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip' -OutFile $zip -UseBasicParsing
        Expand-Archive -LiteralPath $zip -DestinationPath $folder -Force
        $cableSetup = Join-Path $folder 'VBCABLE_Setup_x64.exe'
        if (-not (Test-Path -LiteralPath $cableSetup)) { throw "the download didn't contain VB-CABLE's setup" }
        Write-Step 'Running VB-CABLE setup: allow it when Windows asks'
        Start-Process -FilePath $cableSetup -ArgumentList '-i', '-h' -Verb RunAs -Wait
        $restartNeeded = $true
      } catch {
        Write-Warning "Couldn't set up VB-CABLE ($($_.Exception.Message)). You can set it up later from the equalizer in $AppName."
      }
      Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
    }
  }

  # 4. Start the app
  Write-Step "Starting $AppName"
  Start-Process -FilePath $exe

  Write-Host ''
  Write-Host "$AppName $($release.tag_name) is installed. Its icon is in the system tray; right-click it for settings." -ForegroundColor Green
  if ($restartNeeded) {
    Write-Host 'Restart Windows to finish setting up the equalizer.' -ForegroundColor Yellow
  }
  Write-Host "To uninstall: Windows Settings > Apps > Installed apps > $AppName."
  if (Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA "Programs\$AppName\$AppName.exe")) {
    Write-Host "The older version (1.4.0 and before) is still installed. Run only one of them at a time; you can remove the old one in Installed apps." -ForegroundColor Yellow
  }
}
