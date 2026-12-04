#!/usr/bin/env bash
# Сборка приложения для часов. Снимает конфликт ANDROID_HOME/ANDROID_SDK_ROOT.
set -e
cd "$(dirname "$0")/wear-os"
unset ANDROID_SDK_ROOT
if [ -z "$ANDROID_HOME" ]; then
  for d in "/d/Android/Sdk" "$HOME/android-sdk" "$LOCALAPPDATA/Android/Sdk"; do
    [ -d "$d" ] && export ANDROID_HOME="$d" && break
  done
fi
echo "ANDROID_HOME=$ANDROID_HOME"
./gradlew assembleDebug "$@"
echo "APK: $(find app/build/outputs/apk/debug -name '*.apk' 2>/dev/null | head -1)"
