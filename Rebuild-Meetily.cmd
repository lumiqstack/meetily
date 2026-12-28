@echo off
setlocal
rem Update Meetily from GitHub and rebuild it. Double-click it, or run it from
rem any folder. See scripts\windows\rebuild.ps1 for what it does.
rem
rem Machine-specific paths come from Start-Meetily-Vulkan.local.cmd (gitignored),
rem the file the launcher uses. Besides the launcher's own settings it may set:
rem   LIBCLANG_PATH           folder holding libclang.dll
rem   MEETILY_CMAKE_BIN       folder holding cmake.exe
rem   MEETILY_REBUILD_REPORT  file the results are added to

if exist "%~dp0Start-Meetily-Vulkan.local.cmd" call "%~dp0Start-Meetily-Vulkan.local.cmd"
rem One line on purpose: the update can replace this file while it is running.
pwsh -File "%~dp0scripts\windows\rebuild.ps1" %* & pause & exit /b
