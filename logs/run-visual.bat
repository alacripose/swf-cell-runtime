@echo off
cd /d C:\Users\ala\Documents\testport1
set PLANET_TRACE=C:\Users\ala\Documents\testport1\logs\trace.txt
if exist logs\trace.txt del logs\trace.txt
target\debug\window.exe --root . > logs\window.log 2>&1
