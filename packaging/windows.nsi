Unicode True
RequestExecutionLevel user
Name "Photo Manager"
OutFile "${DEST}"
InstallDir "$LOCALAPPDATA\Programs\PhotoManager"
InstallDirRegKey HKCU "Software\PhotoManager" "InstallDir"
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"
!define APPKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhotoManager"
!define MUI_ICON "${STAGE}\PhotoManager.ico"
!define MUI_UNICON "${STAGE}\PhotoManager.ico"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\photo-manager.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Photo Manager"
VIAddVersionKey "FileDescription" "Photo Manager Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Photo Manager contributors"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK "Photo Manager requires 64-bit Windows."
    Abort
  ${EndIf}
FunctionEnd

Section
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File "${STAGE}\photo-manager.exe"
  File "${STAGE}\PhotoManager.ico"
  File "${STAGE}\README.md"
  File "${STAGE}\THIRD-PARTY.txt"
  ${GetParameters} $0
  ${GetOptions} $0 "/EXTRACTONLY" $1
  IfErrors +2
  Return
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\PhotoManager" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${APPKEY}" "DisplayName" "Photo Manager"
  WriteRegStr HKCU "${APPKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${APPKEY}" "DisplayIcon" "$INSTDIR\PhotoManager.ico"
  WriteRegStr HKCU "${APPKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${APPKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${APPKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${APPKEY}" "NoRepair" 1
  CreateShortcut "$SMPROGRAMS\Photo Manager.lnk" "$INSTDIR\photo-manager.exe" "" "$INSTDIR\PhotoManager.ico" 0 SW_SHOWMINIMIZED
  CreateShortcut "$DESKTOP\Photo Manager.lnk" "$INSTDIR\photo-manager.exe" "" "$INSTDIR\PhotoManager.ico" 0 SW_SHOWMINIMIZED
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  Delete "$SMPROGRAMS\Photo Manager.lnk"
  Delete "$DESKTOP\Photo Manager.lnk"
  Delete "$INSTDIR\photo-manager.exe"
  Delete "$INSTDIR\PhotoManager.ico"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\THIRD-PARTY.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${APPKEY}"
  DeleteRegKey HKCU "Software\PhotoManager"
SectionEnd
