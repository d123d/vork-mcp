@echo off
rem Release build while agents still run the old server: Windows locks a running .exe but lets it be renamed.
setlocal
cd /d "%~dp0"
del /q target\release\vork-mcp.old*.exe >nul 2>&1
if exist target\release\vork-mcp.exe ren target\release\vork-mcp.exe vork-mcp.old%RANDOM%.exe
if not defined CARGO_BUILD_JOBS set CARGO_BUILD_JOBS=8
cargo build --release
exit /b %errorlevel%
