# Fabrique une fausse Release GitHub (API statique) pour tester papote-update.sh hors production.
# fake_release.py <dossier> <version> <Nom des .exe> <script papote-update.sh>
import json,os,sys,hashlib,subprocess
T=sys.argv[1]; v=sys.argv[2]; P=sys.argv[3]; R=f"{T}/srv/repos/o/r/releases"
os.makedirs(R+"/assets",exist_ok=True); rel=f"{T}/rel"; os.makedirs(rel,exist_ok=True)
files={"papote-server":"#!/bin/sh\n","papote-update.sh":open(sys.argv[4]).read(),
 "version.json":json.dumps({"version":v}),
 f"{P}-setup-{v}.exe":"SETUP"+v,f"{P}-setup-{v}.exe.sig":"s",f"{P}-portable-{v}.exe":"PORT"+v,f"{P}-portable-{v}.exe.sig":"s",
 "latest.json":json.dumps({"version":v,"platforms":{"windows-x86_64":{"url":f"https://x/maj/{P}-setup-{v}.exe"},"windows-x86_64-portable":{"url":f"https://x/maj/{P}-portable-{v}.exe"}}})}
os.makedirs(f"{T}/sitesrc",exist_ok=True); open(f"{T}/sitesrc/index.html","w").write("site "+v)
subprocess.run(["tar","-czf",f"{rel}/site.tar.gz","-C",f"{T}/sitesrc","."],check=True)
for n,c in files.items(): open(f"{rel}/{n}","w").write(c)
sums="".join(f"{hashlib.sha256(open(f'{rel}/{n}','rb').read()).hexdigest()}  {n}\n" for n in sorted(os.listdir(rel)))
open(f"{rel}/SHA256SUMS","w").write(sums)
subprocess.run(["openssl","pkeyutl","-sign","-rawin","-inkey",f"{T}/k.pem","-in",f"{rel}/SHA256SUMS","-out",f"{rel}/SHA256SUMS.sig"],check=True)
assets=[]
for i,n in enumerate(sorted(os.listdir(rel)),start=1):
  os.replace(f"{rel}/{n}",f"{R}/assets/{i}"); assets.append({"name":n,"id":i})
json.dump({"tag_name":"v"+v,"assets":assets},open(f"{R}/latest","w")); os.rmdir(rel)
