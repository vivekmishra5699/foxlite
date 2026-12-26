; What Foxlite's installer does besides copying it (tauri.windows.conf.json).
;
; Windows only lists a program under Default apps > Web browser if it is
; registered as one. These are the keys `register` in src/win/incoming.rs
; writes too, all of them the owner's own (HKCU).

!define FOXLITE_CLIENT "Software\Clients\StartMenuInternet\Foxlite"
; SHCNE_ASSOCCHANGED: Windows reads the registrations again.
!define FOXLITE_TELL_WINDOWS "System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'"

!macro FOXLITE_CLASS NAME LABEL
  WriteRegStr HKCU "Software\Classes\${NAME}" "" "${LABEL}"
  WriteRegStr HKCU "Software\Classes\${NAME}\DefaultIcon" "" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "Software\Classes\${NAME}\shell\open\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --open "%1"'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro FOXLITE_CLASS "FoxliteURL" "Foxlite Address"
  WriteRegStr HKCU "Software\Classes\FoxliteURL" "URL Protocol" ""
  !insertmacro FOXLITE_CLASS "FoxliteHTML" "Foxlite Web Page"

  WriteRegStr HKCU "${FOXLITE_CLIENT}" "" "Foxlite"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\DefaultIcon" "" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\shell\open\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe"'
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities" "ApplicationName" "Foxlite"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities" "ApplicationIcon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities" "ApplicationDescription" "A small, fast web browser that blocks ads and trackers."
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\StartMenu" "StartMenuInternet" "Foxlite"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\URLAssociations" "http" "FoxliteURL"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\URLAssociations" "https" "FoxliteURL"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\FileAssociations" ".htm" "FoxliteHTML"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\FileAssociations" ".html" "FoxliteHTML"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\FileAssociations" ".shtml" "FoxliteHTML"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\FileAssociations" ".xht" "FoxliteHTML"
  WriteRegStr HKCU "${FOXLITE_CLIENT}\Capabilities\FileAssociations" ".xhtml" "FoxliteHTML"
  WriteRegStr HKCU "Software\RegisteredApplications" "Foxlite" "${FOXLITE_CLIENT}\Capabilities"
  ${FOXLITE_TELL_WINDOWS}
!macroend

; The `foxlite` command (src/win/command.rs), if the owner has it: off their
; Path, while there is still a Foxlite that knows how.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-command'
  ${EndIf}
!macroend

; Not when a newer version is about to take this one's place: Windows would
; forget that Foxlite is the default browser.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ; Another copy may have registered itself since: its keys stay.
    ReadRegStr $R9 HKCU "Software\Classes\FoxliteURL\shell\open\command" ""
    ${If} $R9 == '"$INSTDIR\${MAINBINARYNAME}.exe" --open "%1"'
      DeleteRegValue HKCU "Software\RegisteredApplications" "Foxlite"
      DeleteRegKey HKCU "${FOXLITE_CLIENT}"
      DeleteRegKey HKCU "Software\Classes\FoxliteURL"
      DeleteRegKey HKCU "Software\Classes\FoxliteHTML"
      ${FOXLITE_TELL_WINDOWS}
      ; Sites installed as apps (src/win/apps.rs) start Foxlite: without it
      ; their shortcuts lead nowhere. Their logins and data are the owner's:
      ; they go only with Foxlite's own.
      SetShellVarContext current
      RmDir /r "$SMPROGRAMS\Foxlite Apps"
      ${If} $DeleteAppDataCheckboxState = 1
        RmDir /r "$LOCALAPPDATA\Foxlite Apps"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend
