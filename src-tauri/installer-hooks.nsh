; Pengaman folder pasang: uninstaller menghapus file berdasarkan nama, jadi aplikasi tidak boleh
; dipasang di folder yang sudah berisi file lain. Tombol Next mati untuk folder seperti itu.

!define MUI_DIRECTORYPAGE_TEXT_TOP "Setup will install ODM Colab Studio in the following folder. Choose a new or empty folder: Next stays disabled for a drive root or a folder that already contains other files."

; Hasil di $0: 1 jika folder boleh dipakai. Folder boleh jika belum ada, kosong, bernama
; "ODM Colab Studio", atau sudah berisi aplikasi ini.
Function CheckInstallDir
  Push $1
  StrCpy $0 1
  ${DirState} "$INSTDIR" $1
  ${If} $1 = 1
    ${GetFileName} "$INSTDIR" $1
    ${If} $1 != "ODM Colab Studio"
    ${AndIfNot} ${FileExists} "$INSTDIR\odm-colab-studio.exe"
      StrCpy $0 0
    ${EndIf}
  ${EndIf}
  Pop $1
FunctionEnd

Function .onVerifyInstDir
  Push $0
  Call CheckInstallDir
  ${If} $0 = 0
    Pop $0
    Abort
  ${EndIf}
  Pop $0
FunctionEnd

; Pemasangan tanpa layar (/S, /P) tidak melewati halaman pilih folder.
!macro NSIS_HOOK_PREINSTALL
  Push $0
  Call CheckInstallDir
  ${If} $0 = 0
    Pop $0
    Abort "The folder $INSTDIR already contains other files. Choose a new or empty folder."
  ${EndIf}
  Pop $0
!macroend
