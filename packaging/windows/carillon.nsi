; Instalador do Carillon para Windows (NSIS 3). Instala só para o usuário atual
; (%LOCALAPPDATA%\Programs\Carillon), sem pedir administrador: assim a
; atualização automática continua trocando o executável sozinha.
;
; makensis -DVERSION=0.6.0 -DEXE=carillon.exe -DICON=carillon.ico -DREADME=LEIA-ME.txt \
;          -DOUTFILE=Carillon-Setup.exe carillon.nsi

Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"

!define APP "Carillon"
!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\Carillon"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"

Name "${APP}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Carillon"
InstallDirRegKey HKCU "${UNINST}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "Carillon ${VERSION}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Carillon"
VIAddVersionKey "FileDescription" "Instalador do Carillon"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "Instalar o Carillon ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Conversas, chamadas de voz, compartilhamento de tela e arquivos direto de PC para PC, sem servidor central.$\r$\n$\r$\nO Carillon é instalado só para você (não precisa de administrador) e se atualiza sozinho.$\r$\n$\r$\nSe ele estiver aberto, vai ser fechado para a instalação."
!define MUI_FINISHPAGE_RUN "$INSTDIR\Carillon.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Abrir o Carillon agora"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "PortugueseBR"

!macro CloseRunning
  ; pede para fechar; se não fechar em 2 s, força
  nsExec::Exec 'taskkill /IM Carillon.exe'
  Sleep 2000
  nsExec::Exec 'taskkill /F /IM Carillon.exe'
  Sleep 500
!macroend

Section "Carillon (obrigatório)" SecMain
  SectionIn RO
  !insertmacro CloseRunning
  SetOutPath "$INSTDIR"
  File "/oname=Carillon.exe" "${EXE}"
  File "/oname=LEIA-ME.txt" "${README}"
  WriteUninstaller "$INSTDIR\Desinstalar.exe"
  CreateShortcut "$SMPROGRAMS\Carillon.lnk" "$INSTDIR\Carillon.exe" "" "$INSTDIR\Carillon.exe" 0
  WriteRegStr HKCU "${UNINST}" "DisplayName" "Carillon"
  WriteRegStr HKCU "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST}" "Publisher" "Carillon"
  WriteRegStr HKCU "${UNINST}" "URLInfoAbout" "https://github.com/ludoviciphilip/carillon"
  WriteRegStr HKCU "${UNINST}" "DisplayIcon" "$INSTDIR\Carillon.exe"
  WriteRegStr HKCU "${UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST}" "UninstallString" '"$INSTDIR\Desinstalar.exe"'
  WriteRegStr HKCU "${UNINST}" "QuietUninstallString" '"$INSTDIR\Desinstalar.exe" /S'
  WriteRegDWORD HKCU "${UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINST}" "EstimatedSize" 50000
SectionEnd

Section "Atalho na área de trabalho" SecDesktop
  CreateShortcut "$DESKTOP\Carillon.lnk" "$INSTDIR\Carillon.exe" "" "$INSTDIR\Carillon.exe" 0
SectionEnd

Section /o "Iniciar com o Windows (minimizado na bandeja)" SecAuto
  WriteRegStr HKCU "${RUNKEY}" "Carillon" '"$INSTDIR\Carillon.exe" --minimized'
SectionEnd

LangString DESC_Main ${LANG_PORTUGUESEBR} "O aplicativo."
LangString DESC_Desktop ${LANG_PORTUGUESEBR} "Um atalho do Carillon na área de trabalho."
LangString DESC_Auto ${LANG_PORTUGUESEBR} "Abre o Carillon escondido na bandeja quando você entra no Windows, para receber mensagens e chamadas. Dá para mudar depois nas Configurações."
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} $(DESC_Main)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} $(DESC_Desktop)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecAuto} $(DESC_Auto)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  !insertmacro CloseRunning
  Delete "$INSTDIR\Carillon.exe"
  Delete "$INSTDIR\LEIA-ME.txt"
  Delete "$INSTDIR\Desinstalar.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Carillon.lnk"
  Delete "$DESKTOP\Carillon.lnk"
  DeleteRegValue HKCU "${RUNKEY}" "Carillon"
  DeleteRegKey HKCU "${UNINST}"
  ; a conta, os amigos e as conversas ficam em %APPDATA%\Carillon (não apagamos:
  ; sem a frase de recuperação ou um backup, a conta se perderia)
  MessageBox MB_OK|MB_ICONINFORMATION "O Carillon foi removido.$\r$\n$\r$\nSua conta, amigos e conversas continuam guardados em:$\r$\n$APPDATA\Carillon$\r$\n$\r$\nSe quiser apagar tudo, apague essa pasta (antes, confira que anotou sua frase de recuperação)." /SD IDOK
SectionEnd
