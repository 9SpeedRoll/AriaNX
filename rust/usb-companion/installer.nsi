; Compile via installer.ps1 from the verified portable package.
Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "x64.nsh"

Name "Aria Link"
Caption "Aria Link Setup"
OutFile "${OUTPUT}"
!define MUI_ICON "aria-link.ico"
!define MUI_UNICON "aria-link.ico"
!define MUI_ABORTWARNING
!define MUI_INSTFILESPAGE_FINISHHEADER_TEXT "Aria Link is ready"
!define MUI_PAGE_HEADER_TEXT "Installing Aria Link"
!define MUI_PAGE_HEADER_SUBTEXT "Setting up the app and USB helper for your Windows account."
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
AutoCloseWindow true
ShowInstDetails nevershow
VIProductVersion "${NUMERIC_VERSION}"
VIAddVersionKey "ProductName" "Aria Link"
VIAddVersionKey "CompanyName" "9SpeedRoll"
VIAddVersionKey "FileDescription" "Aria Link Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "9SpeedRoll Team"

; The packaging check redirects all three destinations at compile time.
!ifdef TEST_ROOT
    !define ROOT "${TEST_ROOT}\Aria Link"
    !define SHORTCUT "${TEST_ROOT}\Aria Link.lnk"
    !define REGKEY "Software\AriaLinkSetupTest-${TEST_ID}"
!else
    !define ROOT "$LOCALAPPDATA\Programs\Aria Link"
    !define SHORTCUT "$SMPROGRAMS\Aria Link.lnk"
    !define REGKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\AriaLink"
!endif
InstallDir "${ROOT}"

!macro fail message
    MessageBox MB_OK|MB_ICONEXCLAMATION "${message}" /SD IDOK
    SetErrorLevel 1
    Abort
!macroend

!macro prepare
    ${IfNot} ${RunningX64}
        !insertmacro fail "Aria Link requires 64-bit Windows."
    ${EndIf}
    SetShellVarContext current
    SetRegView 64
    StrCpy $INSTDIR "${ROOT}"
    ; Avoid overlapping upgrades and uninstalls in the same session.
    System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\AriaLinkSetup") p .r0 ?e'
    Pop $1
    ${If} $1 == 183
        !insertmacro fail "Another Aria Link setup is already running."
    ${EndIf}
!macroend

Function .onInit
    !insertmacro prepare
FunctionEnd

Function un.onInit
    !insertmacro prepare
FunctionEnd

; Never stop a live stream to upgrade. Check both executables before changing files.
!macro checkClosed file
    IfFileExists "$INSTDIR\app\${file}" 0 done_${file}
    ClearErrors
    FileOpen $0 "$INSTDIR\app\${file}" a
    ${If} ${Errors}
        !insertmacro fail "Close Aria Link and its USB helper, then try again."
    ${EndIf}
    FileClose $0
    done_${file}:
!macroend

; Delete only files in the verified portable manifest, even on uninstall.
!macro removePayload folder
    !include "${DELETE_LIST}"
    RMDir "$INSTDIR\${folder}"
!macroend

Section "Install"
    ReadRegStr $0 HKCU "${REGKEY}" "InstallLocation"
    ${If} $0 != "$INSTDIR"
    ${AndIf} ${FileExists} "$INSTDIR\*.*"
        !insertmacro fail "The Aria Link folder is already in use. Move it aside and try again."
    ${EndIf}
    !insertmacro checkClosed "aria-link.exe"
    !insertmacro checkClosed "aria-link-usb.exe"
    ${If} ${FileExists} "$INSTDIR\previous\*.*"
        !insertmacro fail "Check the previous folder in $INSTDIR before updating."
    ${EndIf}
    SetOutPath "$INSTDIR\incoming"
    File "${PAYLOAD}\*"
    SetOutPath "$INSTDIR"
    ClearErrors
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    IfErrors failed
    IfFileExists "$INSTDIR\app\*.*" 0 activate
    Rename "$INSTDIR\app" "$INSTDIR\previous"
    IfErrors failed
    activate:
    Rename "$INSTDIR\incoming" "$INSTDIR\app"
    IfErrors 0 installed
    Rename "$INSTDIR\previous" "$INSTDIR\app"
    failed:
    !insertmacro removePayload "incoming"
    !insertmacro fail "Windows could not finish installing Aria Link. Check the installation folder and retry."
    installed:
    !insertmacro removePayload "previous"
    SetOutPath "$INSTDIR\app"
    ClearErrors
    CreateShortcut "${SHORTCUT}" "$INSTDIR\app\aria-link.exe"
    WriteRegStr HKCU "${REGKEY}" "DisplayName" "Aria Link"
    WriteRegStr HKCU "${REGKEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${REGKEY}" "Publisher" "9SpeedRoll"
    WriteRegStr HKCU "${REGKEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${REGKEY}" "DisplayIcon" "$INSTDIR\app\aria-link.exe"
    WriteRegStr HKCU "${REGKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegStr HKCU "${REGKEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
    WriteRegDWORD HKCU "${REGKEY}" "NoModify" 1
    WriteRegDWORD HKCU "${REGKEY}" "NoRepair" 1
    WriteRegDWORD HKCU "${REGKEY}" "EstimatedSize" ${SIZE_KB}
    ${If} ${Errors}
        !insertmacro fail "Windows could not register Aria Link. Run setup again to repair it."
    ${EndIf}
    IfSilent +2
    Exec '"$INSTDIR\app\aria-link.exe"'
SectionEnd

Section "Uninstall"
    ReadRegStr $0 HKCU "${REGKEY}" "InstallLocation"
    ${If} $0 != "$INSTDIR"
        !insertmacro fail "Aria Link is not installed for this Windows account."
    ${EndIf}
    !insertmacro checkClosed "aria-link.exe"
    !insertmacro checkClosed "aria-link-usb.exe"
    Delete "${SHORTCUT}"
    !insertmacro removePayload "app"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
    DeleteRegKey HKCU "${REGKEY}"
SectionEnd
