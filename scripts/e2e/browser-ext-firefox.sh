#!/usr/bin/env bash
# The browser extension in a real Firefox, driven over Marionette (python3 only, no geckodriver):
#   scripts/e2e/browser-ext-firefox.sh        run it ON the build host, from anywhere
# Needs: a built debug `ndm`, Node >= 22, and a Firefox that is not a snap (a snap cannot see the
# native host of a throwaway HOME); Playwright's does. Override with FF=/path/to/firefox.
# Everything (HOME, profile, NDM_HOME) lives under one /tmp directory and is removed at the end.
set -u
cd "$(dirname "$0")/../.."
ROOT=$PWD; REAL=$HOME
N=${NDM:-$ROOT/target/debug/ndm}
NODE=${NODE:-$(command -v node || ls -d "$REAL"/.nvm/versions/node/*/bin/node | tail -1)}
FF=${FF:-$(ls -d "$REAL"/.cache/ms-playwright/firefox-*/firefox/firefox | tail -1)}
T=$(mktemp -d /tmp/ndm-ff-e2e.XXXXXX); export T N
PORT=$((20000 + $$ % 20000)); export PORT
"$NODE" apps/browser-ext/build.mjs firefox >/dev/null || exit 2
export EXT=$ROOT/apps/browser-ext/dist/firefox
python3 scripts/e2e/rangeserver.py "$PORT" 4000000 & A=$!
export HOME=$T NDM_HOME=$T/h; mkdir -p "$T/.mozilla" "$T/prof" "$T/bdl"
F=
cleanup() { kill $F $A 2>/dev/null; "$N" daemon stop >/dev/null 2>&1; sleep 1; rm -rf "$T"; }
trap cleanup EXIT
"$N" native-host install --browser firefox && "$N" list >/dev/null
cat > $T/prof/user.js <<P
user_pref("marionette.port", $((PORT + 1)));
user_pref("browser.download.folderList", 2);
user_pref("browser.download.dir", "$T/bdl");
user_pref("browser.download.useDownloadDir", true);
user_pref("browser.download.always_ask_before_handling_new_types", false);
user_pref("browser.helperApps.neverAsk.saveToDisk", "application/octet-stream");
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
P
"$FF" --headless --marionette --no-remote --profile "$T/prof" about:blank >"$T/ff.log" 2>&1 & F=$!
timeout 200 python3 - <<'P'
import socket,json,time,os,subprocess
T,N=os.environ['T'],os.environ['N']; B='http://127.0.0.1:'+os.environ['PORT']; bad=0
for i in range(60):
    try: s=socket.create_connection(('127.0.0.1',int(os.environ['PORT'])+1),2); break
    except OSError: time.sleep(.5)
s.settimeout(30); buf=b''
def rd():
    global buf
    while b':' not in buf: buf+=s.recv(4096)
    n,buf=buf.split(b':',1); n=int(n)
    while len(buf)<n: buf+=s.recv(65536)
    m,buf=buf[:n],buf[n:]; return json.loads(m)
rd(); k=0
def c(cmd,**p):
    global k; k+=1; m=json.dumps([0,k,cmd,p]).encode(); s.sendall(str(len(m)).encode()+b':'+m); r=rd()
    if r[2]: raise SystemExit(f'{cmd}: {r[2]}')
    return r[3]
def ok(b,t):
    global bad; bad+=not b; print('ok  ' if b else 'FAIL','-',t)
c('WebDriver:NewSession'); ok(c('Addon:Install',path=os.environ['EXT'],temporary=True)['value']=='capture@ndm.dev','the add-on loads'); time.sleep(2)
jobs=lambda: subprocess.run([N,'list'],capture_output=True,text=True).stdout
def go(u):
    try: c('WebDriver:SetTimeouts',pageLoad=2500); c('WebDriver:Navigate',url=u)
    except SystemExit: pass  # a download is not a page: the navigation never ends
def wait(f,t=25):
    e=time.time()+t
    while time.time()<e:
        if f(): return True
        time.sleep(.4)
    return False
go(B+'/big.bin?size=20000000')
ok(wait(lambda:'big.bin' in jobs()),'a large download reaches NDM'); 
find=lambda n:[os.path.join(d,x) for d,_,f in os.walk(T) for x in f if x==n]
ok(wait(lambda:any(os.path.getsize(p)==20000000 for p in find('big.bin'))),'and is saved whole: '+str(find('big.bin')).replace(T,''))
time.sleep(1.5); ok(not [x for x in os.listdir(T+'/bdl') if x.startswith('big')],"Firefox's own copy is gone "+str(os.listdir(T+'/bdl')))
go(B+'/small.bin?size=500000')
ok(wait(lambda:os.path.exists(T+'/bdl/small.bin') and os.path.getsize(T+'/bdl/small.bin')==500000),'a small one stays with Firefox'); ok('small.bin' not in jobs(),'and NDM never saw it')
# A file behind a login: Firefox keeps its copy, also when the server cannot resume it.
# The cookie is Firefox's own; NDM is not given it.
c('WebDriver:SetTimeouts',pageLoad=20000); c('WebDriver:Navigate',url=B+'/sign-in?gate=page')  # any page of the site
c('WebDriver:AddCookie',cookie={'name':'session','value':'ok'})
for name,extra in [('locked.bin',''),('plain.bin','&noranges=1')]:
    go(B+'/'+name+'?size=20000000&gate=page'+extra)
    mine=lambda: os.path.exists(T+'/bdl/'+name) and os.path.getsize(T+'/bdl/'+name)==20000000 and not os.path.exists(T+'/bdl/'+name+'.part')
    ok(wait(mine,45),f'behind a login, Firefox finishes its own {name}: '+str(sorted(os.listdir(T+'/bdl'))))
    ok(name not in jobs(),'and NDM keeps nothing of it')
raise SystemExit(1 if bad else print('all checks passed'))
P
