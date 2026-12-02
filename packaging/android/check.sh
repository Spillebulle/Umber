#!/bin/sh
# Check that the Rust and Java halves of the Android build agree.
#
#   sh packaging/android/check.sh
#
# Rust calls the activity's methods by name and signature, the library is loaded
# by name, and the updater writes a file a provider then serves by name. Nothing
# compiles one half against the other, so a rename is a crash on a tablet and
# silence everywhere else. Needs no SDK, so it runs on every push.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$root"

fail() { printf 'android: %s\n' "$1" >&2; exit 1; }
ok()   { printf '  ok  %s\n' "$1"; }

rust=crates/umber-app/src/android.rs
java=packaging/android/app/src/main/java/io/github/spillebulle/umber
activity=$java/UmberActivity.java
manifest=packaging/android/app/src/main/AndroidManifest.xml
gradle=packaging/android/app/build.gradle

# Every public method the two sides share, as Java spells it and as JNI does.
# The signature is looked for among the lines just after the name, so a call
# cannot borrow another method's.
pair() { # name, java declaration, jni signature
    grep -qF "public $2" "$activity" || fail "UmberActivity has no '$2'"
    case "$1" in
        # These four go through `ask`, which states one signature for all.
        deliver|openUrl|copyText|installApk) near=$(grep -F -A 8 'let answer = string_call(what' "$rust") ;;
        *) near=$(grep -F -A 2 "jni_str!(\"$1\")" "$rust") ;;
    esac
    grep -qF "jni_str!(\"$1\")" "$rust" || fail "android.rs never calls $1"
    printf '%s' "$near" | grep -qF "jni_sig!(\"$3\")" || fail "$1 is not called with $3"
    ok "$1"
}
S='Ljava/lang/String;'
pair pickFiles  'void pickFiles(String mime, boolean several)' "(${S}Z)V"
pair createFile 'void createFile(String name, String mime, String extensions)' "($S$S$S)V"
pair takeResult 'String takeResult()' "()$S"
pair deliver    'String deliver(String path)' "($S)$S"
pair openUrl    'String openUrl(String url)' "($S)$S"
pair copyText   'String copyText(String text)' "($S)$S"
pair installApk 'String installApk(String path)' "($S)$S"

# And no eighth: a call added on the Rust side has to be added above.
called=$(grep -o 'jni_str!("[A-Za-z]*")' "$rust" | sort -u | wc -l | tr -d ' ')
[ "$called" = 7 ] || fail "android.rs calls $called methods and this checks 7"

# The library Android loads is the crate's own name.
grep -q 'android:value="umber_app"' "$manifest" || fail "the manifest loads another library"
grep -q '^name = "umber-app"' crates/umber-app/Cargo.toml || fail "umber-app has been renamed"
ok "the library is libumber_app.so"

# The package the updater writes is the one the provider serves.
for f in "$java/UpdateProvider.java" crates/umber-app/src/update/apply.rs; do
    grep -q 'umber-update\.apk"' "$f" || fail "$f names another update"
done
grep -q '"cache/updates/" + NAME' "$java/UpdateProvider.java" || fail "the provider looks elsewhere"
grep -q 'temp_dir().join("updates")' crates/umber-app/src/update/apply.rs || fail "the updater writes elsewhere"
grep -q '("TMPDIR", files.join("cache"))' "$rust" || fail "TMPDIR is not files/cache"
ok "the update is written where the installer reads it"

# One application id across every platform.
id=$(sed -n 's/^pub const APP_ID: &str = "\(.*\)";.*$/\1/p' crates/umber-app/src/taskbar.rs)
[ -n "$id" ] || fail "no APP_ID in taskbar.rs"
grep -q "applicationId = '$id'" "$gradle" || fail "applicationId is not $id"
grep -q "android:authorities=\"$id.updates\"" "$manifest" || fail "the provider is not $id.updates"
grep -q "\"$id.updates\"" "$java/UpdateProvider.java" || fail "UpdateProvider is not $id.updates"
ok "the application id is $id"
