@echo off
dotnet fsi --exec "%~dp0make.fsx" -- %*
exit /b %errorlevel%
