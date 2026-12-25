; Moonbase Bridge installer. Built on Linux: node tools/installer-win.mjs (it passes every -D value).
; Per user, no administrator rights. Exit codes: 0 ok, 2 aborted, 3 Bridge still running or files locked,
; 4 unsupported Windows, 5 bad folder.
Unicode true

!macro MBB_REQUIRE NAME
  !ifndef ${NAME}
    !error "installer.nsi: pass -D${NAME}=<value> (use tools/installer-win.mjs)"
  !endif
!macroend
!insertmacro MBB_REQUIRE VERSION
!insertmacro MBB_REQUIRE VERSION4
!insertmacro MBB_REQUIRE APP_ID
!insertmacro MBB_REQUIRE APP_NAME
!insertmacro MBB_REQUIRE INSTALL_DIR
!insertmacro MBB_REQUIRE EXTRA_ARGS
!insertmacro MBB_REQUIRE LNK_ARGS
!insertmacro MBB_REQUIRE DATA_DIR
!insertmacro MBB_REQUIRE STUDIO_URL
!insertmacro MBB_REQUIRE REPO_URL
!insertmacro MBB_REQUIRE PACKAGE_DIR
!insertmacro MBB_REQUIRE OUT_FILE
!insertmacro MBB_REQUIRE FILES_NSH

!ifndef COMPRESSOR
  !define COMPRESSOR "/SOLID lzma"
!endif
SetCompressor ${COMPRESSOR}
!if "${COMPRESSOR}" == "/SOLID lzma"
  SetCompressorDictSize 64
!endif

!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define APPROVED_KEY "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
; The names of the "stop" shortcut in both languages (lang-en.nsh and lang-pl.nsh), so that an upgrade
; or an uninstall removes the one the other language made.
!define STOP_LNK_EN "Stop ${APP_NAME}"
!define STOP_LNK_PL "Zatrzymaj ${APP_NAME}"

; The icon of setup.exe and uninstall.exe. MUI wants these before MUI2.nsh is included.
!ifdef ICON
  !define MUI_ICON "${ICON}"
  !define MUI_UNICON "${ICON}"
!endif

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "Sections.nsh"
!include "WinVer.nsh"
!include "x64.nsh"
!include "${FILES_NSH}"

!insertmacro GetParameters
!insertmacro GetOptions
!insertmacro GetSize
!insertmacro un.GetParameters
!insertmacro un.GetOptions

Var MbbLaunch
Var MbbWaitPid

Name "${APP_NAME}"
OutFile "${OUT_FILE}"
InstallDir "${INSTALL_DIR}"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
ManifestDPIAware true
ManifestSupportedOS Win10
CRCCheck on
BrandingText "${APP_NAME} ${VERSION}"

; Win32_Process of moonbase-bridge.exe and ffmpeg.exe whose folder is exactly $env:MBB_DIR.
; MBB_ACT=stop kills them and waits up to 15 s. It prints how many are still alive ($$ is a PowerShell $).
!define MBB_PS_STOP "$$d=[IO.Path]::GetFullPath($$env:MBB_DIR).TrimEnd('\');$$l=@(Get-CimInstance Win32_Process|Where-Object{($$_.Name -ieq 'moonbase-bridge.exe' -or $$_.Name -ieq 'ffmpeg.exe') -and $$_.ExecutablePath -and [IO.Path]::GetDirectoryName($$_.ExecutablePath) -ieq $$d});if($$env:MBB_ACT -eq 'stop' -and $$l.Count -gt 0){$$i=@($$l|ForEach-Object{$$_.ProcessId});Stop-Process -Id $$i -Force -ErrorAction SilentlyContinue;Wait-Process -Id $$i -Timeout 15 -ErrorAction SilentlyContinue;$$l=@(Get-Process -Id $$i -ErrorAction SilentlyContinue)};$$l.Count"
; moonbase-bridge.exe from any other folder: their paths, joined with "; ".
!define MBB_PS_OTHERS "$$d=[IO.Path]::GetFullPath($$env:MBB_DIR).TrimEnd('\');(@(Get-CimInstance Win32_Process|Where-Object{$$_.Name -ieq 'moonbase-bridge.exe' -and $$_.ExecutablePath -and [IO.Path]::GetDirectoryName($$_.ExecutablePath) -ine $$d}|ForEach-Object{$$_.ExecutablePath}) -join '; ')"
!define MBB_POWERSHELL `"$WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command`

; The same code for the installer (P empty) and the uninstaller (P = "un.").
; Registers: R0..R5 are scratch, R1 = exit code and R2 = output of PowerShell, R3 = result.
!macro MBB_STOP_FUNCS P
  ; Runs PowerShell with R0 = "count" or "stop"; R3 = processes of this folder still alive (0 when unknown).
  Function ${P}MbbCount
    System::Call 'kernel32::SetEnvironmentVariable(t "MBB_DIR", t "$INSTDIR")i'
    System::Call 'kernel32::SetEnvironmentVariable(t "MBB_ACT", t "$R0")i'
    nsExec::ExecToStack `${MBB_POWERSHELL} "${MBB_PS_STOP}"`
    Pop $R1
    Pop $R2
    StrCpy $R3 0
    ${If} $R1 == 0
      StrCpy $R3 $R2 1
    ${EndIf}
  FunctionEnd

  ; R3 = 1 when moonbase-bridge.exe or ffmpeg.exe in $INSTDIR cannot be opened for writing.
  Function ${P}MbbLocked
    StrCpy $R3 0
    ${If} ${FileExists} "$INSTDIR\moonbase-bridge.exe"
      ClearErrors
      FileOpen $R5 "$INSTDIR\moonbase-bridge.exe" a
      ${If} ${Errors}
        StrCpy $R3 1
      ${Else}
        FileClose $R5
      ${EndIf}
    ${EndIf}
    ${If} ${FileExists} "$INSTDIR\ffmpeg.exe"
      ClearErrors
      FileOpen $R5 "$INSTDIR\ffmpeg.exe" a
      ${If} ${Errors}
        StrCpy $R3 1
      ${Else}
        FileClose $R5
      ${EndIf}
    ${EndIf}
  FunctionEnd

  Function ${P}MbbEnsureStopped
    ${IfNot} ${FileExists} "$INSTDIR\moonbase-bridge.exe"
    ${AndIfNot} ${FileExists} "$INSTDIR\ffmpeg.exe"
      Return
    ${EndIf}
    StrCpy $R0 count
    Call ${P}MbbCount
    ${If} $R3 != 0
      MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "$(BRIDGE_RUNNING)" /SD IDOK IDOK stop
      Abort
      stop:
      StrCpy $R0 stop
      Call ${P}MbbCount
    ${EndIf}
    StrCpy $R4 0
    ${Do}
      Call ${P}MbbLocked
      ${If} $R3 == 0
        ${ExitDo}
      ${EndIf}
      IntOp $R4 $R4 + 1
      ${If} $R4 < 3
        Sleep 1000
      ${Else}
        MessageBox MB_RETRYCANCEL|MB_ICONSTOP "$(BRIDGE_LOCKED)" /SD IDCANCEL IDRETRY retry
        SetErrorLevel 3
        Abort
        retry:
        StrCpy $R4 0
      ${EndIf}
    ${Loop}
  FunctionEnd
!macroend
!insertmacro MBB_STOP_FUNCS ""
!insertmacro MBB_STOP_FUNCS "un."

; Update from the tray: the running Bridge exits by itself, so wait for it (at most 30 s) before the
; force-stop in MbbEnsureStopped. MbbWaitPid is 0 or a positive process id.
Function MbbWaitForPid
  ${If} $MbbWaitPid > 0
    System::Call 'kernel32::OpenProcess(i 0x00100000, i 0, i $MbbWaitPid)p.r0'
    ${If} $0 <> 0
      System::Call 'kernel32::WaitForSingleObject(p r0, i 30000)i.r1'
      System::Call 'kernel32::CloseHandle(p r0)i.r1'
    ${EndIf}
  ${EndIf}
FunctionEnd

; Interactive only: Bridge copies in other folders are not stopped, the user is told.
Function MbbWarnOthers
  System::Call 'kernel32::SetEnvironmentVariable(t "MBB_DIR", t "$INSTDIR")i'
  nsExec::ExecToStack `${MBB_POWERSHELL} "${MBB_PS_OTHERS}"`
  Pop $R1
  Pop $R2
  ${If} $R1 == 0
  ${AndIf} $R2 != ""
  ${AndIf} $R2 != "$\r$\n"
    MessageBox MB_OK|MB_ICONINFORMATION "$(BRIDGE_OTHER)" /SD IDOK
  ${EndIf}
FunctionEnd

; R9 = 1 when $INSTDIR is a folder with files in it and without moonbase-bridge.exe.
Function MbbDirBad
  StrCpy $R9 0
  ${If} ${FileExists} "$INSTDIR\*.*"
  ${AndIfNot} ${FileExists} "$INSTDIR\moonbase-bridge.exe"
    FindFirst $R8 $R7 "$INSTDIR\*.*"
    scan:
    StrCmp $R7 "" scanned
    StrCmp $R7 "." next
    StrCmp $R7 ".." next
    StrCpy $R9 1
    Goto scanned
    next:
    FindNext $R8 $R7
    Goto scan
    scanned:
    FindClose $R8
  ${EndIf}
FunctionEnd

!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TEXT "$(WELCOME_TEXT)"
!define MUI_DIRECTORYPAGE_TEXT_TOP "$(DIR_TEXT)"
!define MUI_FINISHPAGE_TEXT "$(FIN_TEXT)"
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(FIN_RUN)"
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchBridge
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(FIN_STUDIO)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION OpenStudio

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE DirLeave
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_COMPONENTS
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Polish"
!include /CHARSET=UTF8 "${__FILEDIR__}/lang-en.nsh"
!include /CHARSET=UTF8 "${__FILEDIR__}/lang-pl.nsh"

VIProductVersion "${VERSION4}"
!macro MBB_VERSION_INFO LANG
  VIAddVersionKey /LANG=${LANG} "ProductName" "${APP_NAME}"
  VIAddVersionKey /LANG=${LANG} "CompanyName" "Moonbase Systems"
  VIAddVersionKey /LANG=${LANG} "FileDescription" "${APP_NAME} setup"
  VIAddVersionKey /LANG=${LANG} "FileVersion" "${VERSION}"
  VIAddVersionKey /LANG=${LANG} "ProductVersion" "${VERSION}"
  VIAddVersionKey /LANG=${LANG} "LegalCopyright" "MIT OR Apache-2.0; FFmpeg GPLv3"
!macroend
!insertmacro MBB_VERSION_INFO ${LANG_ENGLISH}
!insertmacro MBB_VERSION_INFO ${LANG_POLISH}

Section "$(SEC_MAIN)" SecMain
  SectionIn RO
  Call MbbWaitForPid
  Call MbbEnsureStopped
  !insertmacro MBB_INSTALL_FILES
  WriteUninstaller "$INSTDIR\uninstall.exe"

  SetOutPath "$INSTDIR"
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  Delete "$SMPROGRAMS\${APP_NAME}\${STOP_LNK_EN}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${STOP_LNK_PL}.lnk"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\moonbase-bridge.exe" "${LNK_ARGS}" "$INSTDIR\moonbase-bridge.exe" 0
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\$(LNK_STOP).lnk" "$INSTDIR\stop-bridge.cmd"
  WriteINIStr "$SMPROGRAMS\${APP_NAME}\Moonbase Studio.url" "InternetShortcut" "URL" "${STUDIO_URL}"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Moonbase Systems"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\moonbase-bridge.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "BridgeRunCommand" '"$INSTDIR\moonbase-bridge.exe"${EXTRA_ARGS}'
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINST_KEY}" "URLInfoAbout" "${REPO_URL}"
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "$(SEC_DESKTOP)" SecDesktop
  SetOutPath "$INSTDIR"
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\moonbase-bridge.exe" "${LNK_ARGS}" "$INSTDIR\moonbase-bridge.exe" 0
SectionEnd

Section /o "$(SEC_AUTOSTART)" SecAutostart
  WriteRegStr HKCU "${RUN_KEY}" "${APP_NAME}" '"$INSTDIR\moonbase-bridge.exe"${EXTRA_ARGS}'
SectionEnd

; Hidden, last: an option that is off removes what an earlier install made.
Section "-Options"
  SectionGetFlags ${SecDesktop} $0
  IntOp $0 $0 & ${SF_SELECTED}
  ${If} $0 == 0
    Delete "$DESKTOP\${APP_NAME}.lnk"
  ${EndIf}
  SectionGetFlags ${SecAutostart} $0
  IntOp $0 $0 & ${SF_SELECTED}
  ${If} $0 == 0
    DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
    DeleteRegValue HKCU "${APPROVED_KEY}" "${APP_NAME}"
  ${EndIf}
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} "$(DESC_MAIN)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "$(DESC_DESKTOP)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecAutostart} "$(DESC_AUTOSTART)"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Function .onInit
  SetShellVarContext current
  ${IfNot} ${AtLeastWin10}
  ${OrIfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "$(WIN_UNSUPPORTED)" /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
  System::Call 'kernel32::CreateMutex(p 0, i 1, t "${APP_ID}-setup")p.r1?e'
  Pop $2
  ${If} $2 = 183
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(SETUP_RUNNING)" /SD IDOK
    Abort
  ${EndIf}

  ; Defaults follow the state of an earlier install.
  ReadRegStr $0 HKCU "${UNINST_KEY}" "InstallLocation"
  ${If} $0 != ""
    ${IfNot} ${FileExists} "$DESKTOP\${APP_NAME}.lnk"
      !insertmacro UnselectSection ${SecDesktop}
    ${EndIf}
    ClearErrors
    ReadRegStr $1 HKCU "${RUN_KEY}" "${APP_NAME}"
    ${IfNot} ${Errors}
      !insertmacro SelectSection ${SecAutostart}
    ${EndIf}
  ${EndIf}

  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/DESKTOP=" $R1
  ${IfNot} ${Errors}
    ${If} $R1 == "0"
      !insertmacro UnselectSection ${SecDesktop}
    ${ElseIf} $R1 == "1"
      !insertmacro SelectSection ${SecDesktop}
    ${EndIf}
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/AUTOSTART=" $R1
  ${IfNot} ${Errors}
    ${If} $R1 == "0"
      !insertmacro UnselectSection ${SecAutostart}
    ${ElseIf} $R1 == "1"
      !insertmacro SelectSection ${SecAutostart}
    ${EndIf}
  ${EndIf}

  StrCpy $MbbLaunch 0
  ClearErrors
  ${GetOptions} $R0 "/LAUNCH=" $R1
  ${IfNot} ${Errors}
  ${AndIf} $R1 == "1"
    StrCpy $MbbLaunch 1
  ${EndIf}
  StrCpy $MbbWaitPid 0
  ClearErrors
  ${GetOptions} $R0 "/WAITPID=" $R1
  ${IfNot} ${Errors}
    ; Only digits count: anything else becomes 0 (no wait).
    StrCpy $R2 $R1
    StrCpy $R3 0
    ${If} $R2 != ""
      ${Do}
        StrCpy $R4 $R2 1 $R3
        ${If} $R4 == ""
          ${ExitDo}
        ${EndIf}
        ${If} $R4 < "0"
        ${OrIf} $R4 > "9"
          StrCpy $R2 ""
          ${ExitDo}
        ${EndIf}
        IntOp $R3 $R3 + 1
      ${Loop}
    ${EndIf}
    ${If} $R2 != ""
      IntOp $MbbWaitPid $R2 + 0
    ${EndIf}
  ${EndIf}

  ; A silent install skips the folder page, so the folder is checked here.
  ${If} ${Silent}
    Call MbbDirBad
    ${If} $R9 = 1
      SetErrorLevel 5
      Abort
    ${EndIf}
  ${EndIf}
FunctionEnd

; An update started from the tray brings Bridge back: the new one after a good install ...
Function .onInstSuccess
  ${If} ${Silent}
  ${AndIf} $MbbLaunch == 1
    Call LaunchBridge
  ${EndIf}
FunctionEnd

; ... and the old one when the install failed (it was stopped for the install).
Function .onInstFailed
  ${If} $MbbLaunch == 1
  ${AndIf} ${FileExists} "$INSTDIR\moonbase-bridge.exe"
    Call LaunchBridge
  ${EndIf}
FunctionEnd

Function .onVerifyInstDir
  Call MbbDirBad
  ${If} $R9 = 1
    Abort
  ${EndIf}
FunctionEnd

; Leaving the folder page: warn about other copies of Bridge while the user can still go back.
Function DirLeave
  Call MbbWarnOthers
FunctionEnd

Function LaunchBridge
  SetOutPath "$INSTDIR"
  Exec '"$INSTDIR\moonbase-bridge.exe"${EXTRA_ARGS}'
FunctionEnd

Function OpenStudio
  ExecShell "open" "${STUDIO_URL}"
FunctionEnd

; --- Uninstaller ---------------------------------------------------------------------------------

Section "un.$(UN_MAIN)" SecUnMain
  SectionIn RO
  Call un.MbbEnsureStopped
  !insertmacro MBB_DELETE_FILES
  Delete "$INSTDIR\uninstall.exe"

  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${STOP_LNK_EN}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${STOP_LNK_PL}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Moonbase Studio.url"
  RMDir "$SMPROGRAMS\${APP_NAME}"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
  DeleteRegValue HKCU "${APPROVED_KEY}" "${APP_NAME}"
  DeleteRegKey HKCU "${UNINST_KEY}"
  ; Downloaded updates are never user data.
  ${If} "${DATA_DIR}" != ""
    RMDir /r "${DATA_DIR}\updates"
  ${EndIf}
  SetOutPath "$TEMP"
  RMDir "$INSTDIR"
SectionEnd

; Unchecked by default; /PURGE selects it in a silent uninstall. Videos\Moonbase is never touched.
Section /o "un.$(UN_DATA)" SecUnData
  ${If} "${DATA_DIR}" != ""
    RMDir /r "${DATA_DIR}"
    RMDir "$LOCALAPPDATA\Moonbase"
  ${EndIf}
SectionEnd

!insertmacro MUI_UNFUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecUnMain} "$(UN_DESC_MAIN)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecUnData} "$(UN_DESC_DATA)"
!insertmacro MUI_UNFUNCTION_DESCRIPTION_END

Function un.onInit
  SetShellVarContext current
  ${un.GetParameters} $R0
  ClearErrors
  ${un.GetOptions} $R0 "/PURGE" $R1
  ${IfNot} ${Errors}
    !insertmacro SelectSection ${SecUnData}
  ${EndIf}
FunctionEnd
