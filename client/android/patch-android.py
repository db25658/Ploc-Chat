"""Adapte le projet Android généré par « tauri android init » (lancé par la CI) :
code Kotlin de Ploc, icônes Ploc, permissions et service veilleur, bibliothèque WebSocket.
    python3 client/android/patch-android.py client/src-tauri/gen/android
"""
import pathlib, re, shutil, sys

here = pathlib.Path(__file__).resolve().parent
gen = pathlib.Path(sys.argv[1])
app = gen / "app"
main = app / "src" / "main"

# 1. Code Kotlin (dans le paquet de l'appli, à côté de la MainActivity générée)
act = next(main.rglob("MainActivity.kt"))
for kt in ("MainActivity.kt", "PlocWatchService.kt", "BootReceiver.kt"):
    shutil.copy(here / kt, act.parent / kt)
print("kotlin ->", act.parent)

# 2. Ressources : icônes Ploc (remplacent celles de Tauri), fond de l'icône adaptative, icône de notification
res = main / "res"
shutil.copytree(here.parent / "src-tauri" / "icons" / "android", res, dirs_exist_ok=True)
shutil.copytree(here / "res", res, dirs_exist_ok=True)
bg = res / "values" / "ic_launcher_background.xml"
bg.write_text('<?xml version="1.0" encoding="utf-8"?>\n<resources>\n  <color name="ic_launcher_background">#4F9FF0</color>\n</resources>\n')
print("icônes et ressources copiées")

# 3. Manifeste : permissions, service veilleur, redémarrage au boot
man = main / "AndroidManifest.xml"
m = man.read_text()
perms = """
    <uses-permission android:name="android.permission.POST_NOTIFICATIONS" />
    <uses-permission android:name="android.permission.FOREGROUND_SERVICE" />
    <uses-permission android:name="android.permission.FOREGROUND_SERVICE_REMOTE_MESSAGING" />
    <uses-permission android:name="android.permission.RECEIVE_BOOT_COMPLETED" />
    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
    <uses-permission android:name="android.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS" />
"""
comps = """
        <service android:name=".PlocWatchService" android:exported="false" android:process=":veille"
            android:foregroundServiceType="remoteMessaging" />
        <receiver android:name=".BootReceiver" android:exported="false">
            <intent-filter>
                <action android:name="android.intent.action.BOOT_COMPLETED" />
                <action android:name="android.intent.action.MY_PACKAGE_REPLACED" />
            </intent-filter>
        </receiver>
"""
if "PlocWatchService" not in m:
    m = re.sub(r"(\s*<application)", perms + r"\1", m, count=1)
    m = m.replace("</application>", comps + "    </application>", 1)
man.write_text(m)
print(m)

# 4. Gradle : OkHttp (WebSocket du veilleur)
gr = app / "build.gradle.kts"
g = gr.read_text()
if "okhttp" not in g:
    g = re.sub(r"dependencies\s*\{", 'dependencies {\n    implementation("com.squareup.okhttp3:okhttp:4.12.0")', g, count=1)
    assert "okhttp" in g, "bloc dependencies introuvable"
gr.write_text(g)
print("okhttp ajouté")
