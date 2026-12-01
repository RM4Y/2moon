; 2moon for Windows, client and host together: installer (NSIS, built by
; scripts/build-windows-installer.sh).
;
; Installs moon-server.exe and its DLLs in Program Files, registers the "2moon"
; Windows service (LocalSystem, starts the host in the signed-in session),
; allows it through the firewall, optionally installs the ViGEmBus
; driver for gamepads, VB-CABLE (VB-Audio, donationware) for the client's
; microphone and the Virtual Display Driver (MIT) for a display of the client's
; size, and adds Start menu shortcuts to the admin panel and logs.
; The 2moon app (moon-client.exe: client and Host mode, which drives this service)
; is installed alongside, with Start menu and desktop shortcuts. (Registry keys and the
; install folder keep their "2moon Host" names so updates of earlier hosts work.)
; Data (pairings, settings, logs) lives in %ProgramData%\2moon, readable by
; SYSTEM and Administrators only.
;
; Silent install / uninstall (deployment, winget):
;   2moon-<version>-windows-x86_64-setup.exe /S [/D=C:\path]
;   "C:\Program Files\2moon Host\uninstall.exe" /S     (keeps %ProgramData%\2moon)

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel admin

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef STAGE
  !define STAGE "stage"
!endif
!ifndef OUTFILE
  !define OUTFILE "2moon-host-setup.exe"
!endif

!define APPNAME "2moon"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\2moon-host"
!define ADMIN_URL "http://127.0.0.1:47990/"
!define FWRULE "2moon Host"

Name "${APPNAME}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\2moon Host"
InstallDirRegKey HKLM "${UNINSTKEY}" "InstallLocation"
BrandingText "2moon ${VERSION}"

!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"
!include "Sections.nsh"
!include "FileFunc.nsh"

!define MUI_ICON "2moon.ico"
!define MUI_UNICON "2moon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(FINISH_RUN)"
!define MUI_FINISHPAGE_RUN_FUNCTION OpenAdmin
!define MUI_FINISHPAGE_SHOWREADME ""
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(FINISH_LOGS)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION OpenLogs

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE}\LICENSE.txt"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
; The installer follows the Windows display language; the first one listed is
; the fallback for every other language, so English comes first.
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "French"

; Version tab of the setup .exe properties (after MUI_LANGUAGE: needs ${LANG_ENGLISH}).
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "${APPNAME}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "2moon installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "GPL-3.0-or-later"

; ------------------------------------------------------------------ strings

LangString MSG_NEED64 ${LANG_ENGLISH} "2moon Host requires 64-bit Windows."
LangString MSG_NEED64 ${LANG_FRENCH} "2moon Host nécessite Windows 64 bits."
LangString MSG_SERVICE_FAILED ${LANG_ENGLISH} "The 2moon service could not be installed (code $0). See the installation details."
LangString MSG_SERVICE_FAILED ${LANG_FRENCH} "Le service 2moon n'a pas pu être installé (code $0). Voir les détails de l'installation."
LangString MSG_STOPPING ${LANG_ENGLISH} "Stopping the 2moon host..."
LangString MSG_STOPPING ${LANG_FRENCH} "Arrêt de l'hôte 2moon..."
LangString MSG_KILLING ${LANG_ENGLISH} "The 2moon host is still running: forcing it to stop."
LangString MSG_KILLING ${LANG_FRENCH} "L'hôte 2moon tourne encore : arrêt forcé."
LangString MSG_STILL_RUNNING ${LANG_ENGLISH} "moon-server.exe is still in use; some files may not be replaced."
LangString MSG_STILL_RUNNING ${LANG_FRENCH} "moon-server.exe est encore utilisé ; certains fichiers risquent de ne pas être remplacés."
LangString MSG_VIGEM_PRESENT ${LANG_ENGLISH} "ViGEmBus is already installed."
LangString MSG_VIGEM_PRESENT ${LANG_FRENCH} "ViGEmBus est déjà installé."
LangString MSG_VIGEM_INSTALL ${LANG_ENGLISH} "Installing the ViGEmBus driver (virtual gamepads)..."
LangString MSG_VIGEM_INSTALL ${LANG_FRENCH} "Installation du pilote ViGEmBus (manettes virtuelles)..."
LangString MSG_VBCABLE_PRESENT ${LANG_ENGLISH} "VB-CABLE is already installed."
LangString MSG_VBCABLE_PRESENT ${LANG_FRENCH} "VB-CABLE est déjà installé."
LangString MSG_VBCABLE_INSTALL ${LANG_ENGLISH} "Installing VB-CABLE (virtual microphone, VB-Audio donationware, www.vb-cable.com)..."
LangString MSG_VBCABLE_INSTALL ${LANG_FRENCH} "Installation de VB-CABLE (micro virtuel, donationware de VB-Audio, www.vb-cable.com)..."
LangString NAME_SecVbcable ${LANG_ENGLISH} "Client microphone (VB-CABLE driver)"
LangString NAME_SecVbcable ${LANG_FRENCH} "Micro des clients (pilote VB-CABLE)"
LangString DESC_SecVbcable ${LANG_ENGLISH} "VB-CABLE virtual audio cable by VB-Audio (www.vb-cable.com). Lets this PC receive the microphone of 2moon clients (voice chat). VB-CABLE is donationware: all participations are welcome. Windows asks to confirm the driver installation."
LangString DESC_SecVbcable ${LANG_FRENCH} "Câble audio virtuel VB-CABLE de VB-Audio (www.vb-cable.com). Permet à ce PC de recevoir le micro des clients 2moon (chat vocal). VB-CABLE est un donationware : toute participation est la bienvenue. Windows demande de confirmer l'installation du pilote."
LangString MSG_VDD_PRESENT ${LANG_ENGLISH} "The Virtual Display Driver is already installed."
LangString MSG_VDD_PRESENT ${LANG_FRENCH} "Le Virtual Display Driver est déjà installé."
LangString MSG_VDD_INSTALL ${LANG_ENGLISH} "Installing the Virtual Display Driver (virtual display, MIT licence)..."
LangString MSG_VDD_INSTALL ${LANG_FRENCH} "Installation du Virtual Display Driver (écran virtuel, licence MIT)..."
LangString NAME_SecVdd ${LANG_ENGLISH} "Virtual display (Virtual Display Driver)"
LangString NAME_SecVdd ${LANG_FRENCH} "Écran virtuel (Virtual Display Driver)"
LangString DESC_SecVdd ${LANG_ENGLISH} "Virtual Display Driver (github.com/VirtualDrivers, MIT licence, signed by SignPath Foundation). During a session the host adds a display of the client's exact resolution and refresh rate, the main one while you play; it disappears afterwards. Windows asks to confirm the driver installation."
LangString DESC_SecVdd ${LANG_FRENCH} "Virtual Display Driver (github.com/VirtualDrivers, licence MIT, signé par SignPath Foundation). Pendant une session, l'hôte ajoute un écran à la résolution et à la fréquence exactes du client, principal le temps de jouer ; il disparaît ensuite. Windows demande de confirmer l'installation du pilote."
LangString FINISH_RUN ${LANG_ENGLISH} "Open 2moon (create the host account)"
LangString FINISH_RUN ${LANG_FRENCH} "Ouvrir 2moon (créer le compte de l'hôte)"
LangString FINISH_LOGS ${LANG_ENGLISH} "Open the log folder"
LangString FINISH_LOGS ${LANG_FRENCH} "Ouvrir le dossier des journaux"
LangString LNK_ADMIN ${LANG_ENGLISH} "2moon Administration"
LangString LNK_ADMIN ${LANG_FRENCH} "Administration 2moon"
LangString LNK_LOGS ${LANG_ENGLISH} "2moon Logs"
LangString LNK_LOGS ${LANG_FRENCH} "Journaux 2moon"
LangString LNK_UNINSTALL ${LANG_ENGLISH} "Uninstall 2moon"
LangString LNK_UNINSTALL ${LANG_FRENCH} "Désinstaller 2moon"
LangString NAME_SecHost ${LANG_ENGLISH} "2moon Host (service)"
LangString NAME_SecHost ${LANG_FRENCH} "2moon Host (service)"
LangString MSG_GL_CHECK ${LANG_ENGLISH} "Checking OpenGL..."
LangString MSG_GL_CHECK ${LANG_FRENCH} "Vérification d'OpenGL..."
LangString MSG_GL_MESA ${LANG_ENGLISH} "No OpenGL 2.0 driver: installing Mesa (software OpenGL)."
LangString MSG_GL_MESA ${LANG_FRENCH} "Pas de pilote OpenGL 2.0 : installation de Mesa (OpenGL logiciel)."
LangString NAME_SecApp ${LANG_ENGLISH} "2moon app (client and host)"
LangString NAME_SecApp ${LANG_FRENCH} "Application 2moon (client et hôte)"
LangString DESC_SecApp ${LANG_ENGLISH} "The 2moon app: play on other computers, and manage this host (Host mode) without the web panel. Start menu and desktop shortcuts."
LangString DESC_SecApp ${LANG_FRENCH} "L'application 2moon : jouer sur d'autres ordinateurs, et gérer cet hôte (mode Hôte) sans le panneau web. Raccourcis dans le menu Démarrer et sur le bureau."
LangString NAME_SecFwPublic ${LANG_ENGLISH} "Allow on public networks"
LangString NAME_SecFwPublic ${LANG_FRENCH} "Autoriser sur les réseaux publics"
LangString NAME_SecVigem ${LANG_ENGLISH} "Gamepads (ViGEmBus driver)"
LangString NAME_SecVigem ${LANG_FRENCH} "Manettes (pilote ViGEmBus)"
LangString DESC_SecHost ${LANG_ENGLISH} "The streaming host, run as a Windows service at every start. Reachable from private networks (home, work)."
LangString DESC_SecHost ${LANG_FRENCH} "L'hôte de streaming, lancé en service Windows à chaque démarrage. Accessible depuis les réseaux privés (domicile, travail)."
LangString DESC_SecFwPublic ${LANG_ENGLISH} "Also accept connections when Windows considers the network public (café, hotel Wi-Fi...). Only needed if your home network is set to Public."
LangString DESC_SecFwPublic ${LANG_FRENCH} "Accepter aussi les connexions quand Windows considère le réseau comme public (Wi-Fi de café, d'hôtel...). Utile seulement si votre réseau domestique est réglé sur Public."
LangString DESC_SecVigem ${LANG_ENGLISH} "Virtual Xbox 360 controller driver (ViGEmBus 1.22, Nefarius). Needed for gamepads."
LangString DESC_SecVigem ${LANG_FRENCH} "Pilote de manettes Xbox 360 virtuelles (ViGEmBus 1.22, Nefarius). Nécessaire pour jouer à la manette."
LangString UN_ASK_DATA ${LANG_ENGLISH} "Also delete the 2moon configuration (paired devices, admin account, logs)?"
LangString UN_ASK_DATA ${LANG_FRENCH} "Supprimer aussi la configuration de 2moon (appareils appairés, compte d'administration, journaux) ?"

; ------------------------------------------------------------------ helpers

; Wait until moon-server.exe is no longer running (its file can be opened for
; writing again), after the service was asked to stop. The service stops its
; host process itself; a host left behind (crashed service, manual run) is
; killed after 20 s so an update never fails on "Error opening file for writing".
!macro WAIT_HOST_STOPPED un
Function ${un}WaitHostStopped
  ${IfNot} ${FileExists} "$INSTDIR\moon-server.exe"
    Return
  ${EndIf}
  DetailPrint "$(MSG_STOPPING)"
  StrCpy $R1 0
  ${Do}
    ClearErrors
    FileOpen $R0 "$INSTDIR\moon-server.exe" a
    ${IfNot} ${Errors}
      FileClose $R0
      Return
    ${EndIf}
    IntOp $R1 $R1 + 1
    ${If} $R1 = 40
      DetailPrint "$(MSG_KILLING)"
      nsExec::Exec 'taskkill.exe /F /IM moon-server.exe'
      Pop $R0
    ${ElseIf} $R1 > 60
      DetailPrint "$(MSG_STILL_RUNNING)"
      Return
    ${EndIf}
    Sleep 500
  ${Loop}
FunctionEnd
!macroend
!insertmacro WAIT_HOST_STOPPED ""
!insertmacro WAIT_HOST_STOPPED "un."

Function .onInit
  ; All users: $APPDATA is C:\ProgramData, shortcuts go in the common Start menu.
  SetShellVarContext all
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "$(MSG_NEED64)" /SD IDOK
    Abort
  ${EndIf}
  SetRegView 64
  Call InitFirewallChoice
FunctionEnd

; The 2moon app opens in Host mode while the host has no account, and creates it
; there (no browser needed). Started through Explorer so it does not inherit the
; installer's administrator rights; the web panel stays in the Start menu.
Function OpenAdmin
  ${If} ${FileExists} "$INSTDIR\moon-client.exe"
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\moon-client.exe"'
  ${Else}
    ExecShell "open" "${ADMIN_URL}"
  ${EndIf}
FunctionEnd

Function OpenLogs
  ExecShell "open" "$APPDATA\2moon\logs"
FunctionEnd

; ------------------------------------------------------------------ sections

Section "$(NAME_SecHost)" SecHost
  SectionIn RO
  SetRegView 64
  SetOutPath "$INSTDIR"
  ; Upgrade: stop the running service (and its host) so its files can be replaced.
  nsExec::Exec 'sc.exe stop 2moon'
  Pop $0
  Call WaitHostStopped
  File "${STAGE}\moon-server.exe"
  File "${STAGE}\*.dll"
  File "${STAGE}\LICENSE.txt"
  File "${STAGE}\README.txt"
  File "2moon.ico"
  SetOutPath "$INSTDIR\LICENSES"
  File /r "${STAGE}\LICENSES\*.*"

  ; Data folder: SYSTEM and Administrators only (host key, pairings, admin account).
  CreateDirectory "$APPDATA\2moon\logs"
  nsExec::Exec 'icacls "$APPDATA\2moon" /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F'
  Pop $0

  ; Firewall: let clients reach the host (GameStream ports and the admin panel, all
  ; on this program). Private and domain networks only; the "public networks"
  ; component below widens it.
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${FWRULE}"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall add rule name="${FWRULE}" dir=in action=allow program="$INSTDIR\moon-server.exe" enable=yes profile=private,domain'
  Pop $0
  WriteRegDWORD HKLM "${UNINSTKEY}" "FirewallPublic" 0

  ; The service (replaces an earlier registration) and its first start.
  nsExec::ExecToLog '"$INSTDIR\moon-server.exe" --install-service'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION "$(MSG_SERVICE_FAILED)" /SD IDOK
  ${EndIf}

  ; Start menu (recreated: drops shortcuts named in another language by an earlier install)
  RMDir /r "$SMPROGRAMS\2moon Host"
  CreateDirectory "$SMPROGRAMS\2moon Host"
  ; A web link shows the icon named inside it (a .lnk pointing at it would not).
  Delete "$INSTDIR\Administration 2moon.url"
  WriteINIStr "$SMPROGRAMS\2moon Host\$(LNK_ADMIN).url" "InternetShortcut" "URL" "${ADMIN_URL}"
  WriteINIStr "$SMPROGRAMS\2moon Host\$(LNK_ADMIN).url" "InternetShortcut" "IconFile" "$INSTDIR\moon-server.exe"
  WriteINIStr "$SMPROGRAMS\2moon Host\$(LNK_ADMIN).url" "InternetShortcut" "IconIndex" "0"
  CreateShortcut "$SMPROGRAMS\2moon Host\$(LNK_LOGS).lnk" "$APPDATA\2moon\logs" "" "$INSTDIR\moon-server.exe" 0
  CreateShortcut "$SMPROGRAMS\2moon Host\$(LNK_UNINSTALL).lnk" "$INSTDIR\uninstall.exe"

  ; Programs and Features
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "${UNINSTKEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKLM "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTKEY}" "Publisher" "2moon"
  WriteRegStr HKLM "${UNINSTKEY}" "DisplayIcon" "$INSTDIR\moon-server.exe,0"
  WriteRegStr HKLM "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKLM "${UNINSTKEY}" "URLInfoAbout" "https://github.com/RM4Y/2moon"
  WriteRegDWORD HKLM "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKLM "${UNINSTKEY}" "EstimatedSize" $0

  ; Windows caches icons by path: after an update from a version whose exe had no
  ; icon, Explorer, Start and Task Manager would keep the generic one.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0x1000, p 0, p 0)'
SectionEnd

Section "$(NAME_SecApp)" SecApp
  SetRegView 64
  SetOutPath "$INSTDIR"
  ; An open 2moon app is asked to close so its file can be replaced.
  nsExec::Exec 'taskkill.exe /IM moon-client.exe'
  Pop $0
  Sleep 1000
  File "${STAGE}\moon-client.exe"

  ; The app draws with OpenGL 2.0+. Without a graphics driver that provides it
  ; (virtual machines, Remote Desktop, no driver), install Mesa's software OpenGL next
  ; to it, as the client installer does. Checked again on every install.
  Delete "$INSTDIR\opengl32.dll"
  Delete "$INSTDIR\libgallium_wgl.dll"
  Delete "$INSTDIR\dxil.dll"
  DetailPrint "$(MSG_GL_CHECK)"
  nsExec::Exec '"$INSTDIR\moon-client.exe" --gl-check'
  Pop $R0
  ${If} $R0 == 3
    DetailPrint "$(MSG_GL_MESA)"
    File "${STAGE}\mesa\opengl32.dll"
    File "${STAGE}\mesa\libgallium_wgl.dll"
    File "${STAGE}\mesa\dxil.dll"
    SetOutPath "$INSTDIR\LICENSES"
    File "${STAGE}\mesa\Mesa-license.txt"
    SetOutPath "$INSTDIR"
  ${EndIf}

  ; Start menu: "2moon" at the top level, like most apps; and on the desktop.
  CreateShortcut "$SMPROGRAMS\2moon.lnk" "$INSTDIR\moon-client.exe" "" "$INSTDIR\moon-client.exe" 0
  CreateShortcut "$DESKTOP\2moon.lnk" "$INSTDIR\moon-client.exe" "" "$INSTDIR\moon-client.exe" 0
SectionEnd

Section /o "$(NAME_SecFwPublic)" SecFwPublic
  SetRegView 64
  nsExec::Exec 'netsh advfirewall firewall set rule name="${FWRULE}" new profile=any'
  Pop $0
  WriteRegDWORD HKLM "${UNINSTKEY}" "FirewallPublic" 1
SectionEnd

Section "$(NAME_SecVigem)" SecVigem
  SetRegView 64
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\ViGEmBus" "ImagePath"
  ${If} $0 != ""
    DetailPrint "$(MSG_VIGEM_PRESENT)"
  ${Else}
    SetOutPath "$PLUGINSDIR"
    File "${STAGE}\ViGEmBus_setup.exe"
    DetailPrint "$(MSG_VIGEM_INSTALL)"
    ${If} ${Silent}
      ExecWait '"$PLUGINSDIR\ViGEmBus_setup.exe" /quiet /norestart' $1
    ${Else}
      ExecWait '"$PLUGINSDIR\ViGEmBus_setup.exe" /passive /norestart' $1
    ${EndIf}
    DetailPrint "ViGEmBus : code $1"
    ; The host connects to the driver when a stream starts: restart it to be sure.
    nsExec::Exec 'sc.exe stop 2moon'
    Pop $0
    Call WaitHostStopped
    nsExec::Exec 'sc.exe start 2moon'
    Pop $0
  ${EndIf}
SectionEnd

; The client's microphone is played into "CABLE Input"; the host makes "CABLE Output"
; the default microphone during the stream (crates/moon-server/src/win/mic.rs).
Section "$(NAME_SecVbcable)" SecVbcable
  SetRegView 64
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\VBAudioVACWDM" "ImagePath"
  ${If} $0 != ""
    DetailPrint "$(MSG_VBCABLE_PRESENT)"
  ${Else}
    ; The whole VB-CABLE package, unmodified (its licence).
    SetOutPath "$PLUGINSDIR\vbcable"
    File /r "${STAGE}\vbcable\*"
    DetailPrint "$(MSG_VBCABLE_INSTALL)"
    ; -i install, -h no window of its own (Windows still asks to trust the driver).
    ExecWait '"$PLUGINSDIR\vbcable\VBCABLE_Setup_x64.exe" -i -h' $1
    DetailPrint "VB-CABLE : code $1"
    ; VB-Audio asks for a restart to finish the installation.
    SetRebootFlag true
    SetOutPath "$INSTDIR"
  ${EndIf}
SectionEnd

; The host turns this display on for each session, at the client's size, and off
; afterwards (crates/moon-server/src/display/win32.rs). Installed off.
Section "$(NAME_SecVdd)" SecVdd
  SetRegView 64
  nsExec::ExecToStack `powershell.exe -NoProfile -NonInteractive -Command "if (Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object { $$_.HardwareID -contains 'Root\MttVDD' }) { 'yes' }"`
  Pop $0
  Pop $1
  ${If} $1 != ""
    DetailPrint "$(MSG_VDD_PRESENT)"
  ${Else}
    ; The driver package as released (VirtualDisplayDriver\MttVDD.inf, .dll, .cat) and nefconw.
    SetOutPath "$PLUGINSDIR\vdd"
    File /r "${STAGE}\vdd\*"
    DetailPrint "$(MSG_VDD_INSTALL)"
    ; Its settings folder, with the default settings (the host writes the client's mode there).
    CreateDirectory "C:\VirtualDisplayDriver"
    IfFileExists "C:\VirtualDisplayDriver\vdd_settings.xml" +2
      CopyFiles /SILENT "$PLUGINSDIR\vdd\VirtualDisplayDriver\vdd_settings.xml" "C:\VirtualDisplayDriver"
    ExecWait '"$PLUGINSDIR\vdd\nefconw.exe" install "$PLUGINSDIR\vdd\VirtualDisplayDriver\MttVDD.inf" "Root\MttVDD"' $2
    DetailPrint "Virtual Display Driver : code $2"
    ; Off until a session needs it (otherwise Windows shows an extra display now).
    nsExec::ExecToLog `powershell.exe -NoProfile -NonInteractive -Command "Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object { $$_.HardwareID -contains 'Root\MttVDD' } | Disable-PnpDevice -Confirm:$$false"`
    Pop $0
    SetOutPath "$INSTDIR"
  ${EndIf}
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecHost} $(DESC_SecHost)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecApp} $(DESC_SecApp)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecFwPublic} $(DESC_SecFwPublic)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecVigem} $(DESC_SecVigem)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecVbcable} $(DESC_SecVbcable)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecVdd} $(DESC_SecVdd)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Preselect "public networks" when the previous install had it, and on updates
; from versions before that option (they opened every network profile), so an
; update never cuts off a working setup. (After the sections: needs ${SecFwPublic}.)
Function InitFirewallChoice
  ReadRegStr $0 HKLM "${UNINSTKEY}" "InstallLocation"
  ClearErrors
  ReadRegDWORD $1 HKLM "${UNINSTKEY}" "FirewallPublic"
  ${If} ${Errors}
    ${If} $0 != ""
      !insertmacro SelectSection ${SecFwPublic}
    ${EndIf}
  ${ElseIf} $1 = 1
    !insertmacro SelectSection ${SecFwPublic}
  ${EndIf}
FunctionEnd

; ------------------------------------------------------------------ uninstall

Function un.onInit
  SetShellVarContext all
FunctionEnd

Section "Uninstall"
  SetRegView 64
  nsExec::ExecToLog '"$INSTDIR\moon-server.exe" --uninstall-service'
  Pop $0
  Call un.WaitHostStopped
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${FWRULE}"'
  Pop $0
  nsExec::Exec 'taskkill.exe /IM moon-client.exe'
  Pop $0
  Delete "$INSTDIR\moon-server.exe"
  Delete "$INSTDIR\moon-client.exe"
  Delete "$DESKTOP\2moon.lnk"
  Delete "$SMPROGRAMS\2moon.lnk"
  Delete "$INSTDIR\*.dll"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\2moon.ico"
  Delete "$INSTDIR\Administration 2moon.url"
  RMDir /r "$INSTDIR\LICENSES"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  RMDir /r "$SMPROGRAMS\2moon Host"
  DeleteRegKey HKLM "${UNINSTKEY}"
  ; Silent uninstall keeps the configuration (an uninstall + reinstall keeps pairings).
  MessageBox MB_YESNO|MB_DEFBUTTON2 "$(UN_ASK_DATA)" /SD IDNO IDNO +2
  RMDir /r "$APPDATA\2moon"
  ; ViGEmBus, VB-CABLE and the Virtual Display Driver are left installed: other programs
  ; may use them (Programs and Features / Device Manager to remove them).
SectionEnd
