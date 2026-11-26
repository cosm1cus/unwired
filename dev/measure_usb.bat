@echo off
rem Haptics measurement over the USB cable. Close DS5 Bridge, plug the controller in with a cable.
rem   measure_usb.bat      -> logs\measure\usb3
rem   measure_usb.bat X    -> logs\measure\usb-X
set L=usb3
if not "%~1"=="" set L=usb-%~1
start "" "%~dp0..\ds5-bridge.exe" --measure %L%
