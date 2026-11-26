@echo off
rem Records what a game sends to the DualSense (cable) into logs\measure\game.wav. Default 30 s.
start "" "%~dp0..\ds5-bridge.exe" --record-game %*
