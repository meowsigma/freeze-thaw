"""CLI-only Freeze & Thaw tests on a PID/socket-isolated nested compositor."""
import json, os, pathlib as pl, signal, subprocess as sp, tempfile, time, traceback, sys, shutil, shlex
P=pl.Path
os.umask(0o077)
S=P(os.environ['TMPDIR']).resolve()
required=S/'wl-weston/usr/bin/weston'
if not required.is_file():
    raise SystemExit(f'nested compositor prerequisite missing: {required}')
root=P(tempfile.mkdtemp(prefix='wl-reboot-',dir=S)); print('evidence',root,flush=True)
rt=root/'runtime'; rt.mkdir(mode=0o700)
# Use short runtime name for Wayland and Hyprland UNIX sockets.
short=P('/run/user')/str(os.getuid())/('wt'+format(os.getpid(),'x')); short.symlink_to(rt)
assert short.resolve().is_relative_to(S)
base=dict(os.environ,SHELL='/bin/bash')
for k in ['DISPLAY','WAYLAND_DISPLAY','HYPRLAND_INSTANCE_SIGNATURE','DBUS_SESSION_BUS_ADDRESS','NOTIFY_SOCKET','WAYLAND_SOCKET','CHROME_DESKTOP','LD_PRELOAD','CHROME_USER_DATA_DIR','CHROME_CONFIG_HOME','HERMES_HOME'] : base.pop(k,None)
for k,v in dict(HOME=str(root/'home'), XDG_RUNTIME_DIR=str(short), XDG_STATE_HOME=str(root/'launcher-state'), XDG_CONFIG_HOME=str(root/'config'), XDG_CACHE_HOME=str(root/'cache'), XDG_DATA_HOME=str(root/'data'), DBUS_SESSION_BUS_ADDRESS='unix:path='+str(short/'no-bus'), WL_STRAY_WS='6',HYPRLAND_NO_SD_VARS='1',HYPRLAND_NO_SD_NOTIFY='1',HYPRLAND_NO_RT='1',HYPRLAND_NO_CRASHREPORTER='1',AQ_DRM_DEVICES='/dev/null').items(): base[k]=v
P(base['HOME']).mkdir(); shim=root/'bin'; shim.mkdir(); base['PATH']=str(shim)+':'+base['PATH']; notify=shim/'notify-send'; notify.write_text("""#!/usr/bin/python3
import os, json, sys, time
if path:=os.environ.get('WL_NOTIFY_LOG'):
    with open(path,'a') as f:
        print(json.dumps({'at':time.monotonic(),'argv':sys.argv[1:]}),file=f)
if sys.argv[1:3]==['-a','Freeze & thaw'] and os.environ.get('WL_CLICK')=='yes':
    print('default')
"""); notify.chmod(0o755)
conf=root/'hypr.lua'; conf.write_text(P(__file__).with_name('hypr.lua').read_text()+'\nhl.config({ ecosystem = { no_update_news = true, no_donation_nag = true } })\nhl.monitor({ output = "DP-2", mode = "1920x1080@60", position = "1920x0", scale = 1, reserved_area = { bottom = 24 } })\nhl.monitor({ output = "DP-3", mode = "1920x1080@60", position = "3840x0", scale = 1, reserved_area = { bottom = 24 } })\nhl.monitor({ output = "WAYLAND-1", mode = "1920x1080@60", position = "1920x0", scale = 1, reserved_area = { bottom = 24 } })\n')
script=P(os.environ.get('FREEZE_THAW_BIN', P(__file__).resolve().parents[2]/'target/debug/freeze-thaw')).resolve()
assert script.is_file(), script
chrome='/usr/lib/chromium/chromium'; output_names={1:'HDMI-A-1',2:'WAYLAND-1',3:'DP-3'}
def cmdline(pid):
    try:return P(f'/proc/{pid}/cmdline').read_bytes()
    except OSError:return b''
def stop(pid,nonce,sig=signal.SIGTERM):
    args=cmdline(pid)
    if not args: return  # exited or zombie
    if nonce.encode() not in args:
        raise AssertionError(f'SAFETY: kill -{signal.Signals(sig).name} {pid}: expected nonce {nonce!r} absent; no signal sent')
    try: os.kill(pid,sig)
    except ProcessLookupError: pass
def guard(e):
    assert P(e['XDG_RUNTIME_DIR']).resolve()==rt and rt.is_relative_to(S)
    assert P(e['XDG_STATE_HOME']).resolve().is_relative_to(root)
    assert e['HYPRLAND_INSTANCE_SIGNATURE']==env['HYPRLAND_INSTANCE_SIGNATURE']
    assert (rt/'hypr'/e['HYPRLAND_INSTANCE_SIGNATURE']/'.socket.sock').is_socket()
    assert hypr.poll() is None and str(conf).encode() in cmdline(hypr.pid)
def proc(args,env,log):
    with log.open('ab') as f:return sp.Popen(args,env=env,stdout=f,stderr=f)
def run(args,env,timeout=120):
    if P(args[0]).resolve()==script: guard(env)
    return sp.check_output(args,env=env,text=True,timeout=timeout,stderr=sp.STDOUT).strip()
def wait(fn,t=12):
    end=time.monotonic()+t
    while time.monotonic()<end:
        try:
            if r:=fn():return r
        except (OSError,ValueError,sp.CalledProcessError):pass
        time.sleep(.15)
    raise AssertionError('timeout: '+str(fn))
def hs(*args):
    assert short.resolve() == rt and rt.is_relative_to(S) and env['XDG_RUNTIME_DIR']==str(short)
    assert (rt/'hypr'/env['HYPRLAND_INSTANCE_SIGNATURE']/'.socket.sock').is_socket()
    assert hypr.poll() is None and str(conf).encode() in cmdline(hypr.pid)
    return run(['hyprctl',*args],env)
def rows():return [c for c in json.loads(hs('clients','-j')) if c['mapped']]
def lua(s):
    result=hs('eval',s); assert result=='ok', (s,result)
def dispatch(expr):
    result=hs('dispatch',expr); assert result=='ok', (expr,result)
def browser_profile(pid):
    import shlex
    args=cmdline(pid).decode().rstrip('\0').split('\0')
    if len(args)==1: args=shlex.split(args[0])
    roots=[a.split('=',1)[1] for a in args if a.startswith('--user-data-dir=')]
    assert roots and '--remote-debugging-port=0' in args, args
    return roots[-1]
def show_workspace(ws, mon):
    current = next((w for w in json.loads(hs('workspaces','-j')) if w['id']==ws),None)
    if current and current['monitor']!=mon:
        dispatch(f'hl.dsp.workspace.move({{ workspace="{ws}", monitor="{mon}" }})')
    dispatch(f'hl.dsp.focus({{ monitor = "{mon}" }})')
    dispatch(f'hl.dsp.focus({{ workspace = "{ws}" }})')
def choose_browser_tab(addr,i,count):
    assert 0 <= i < count and i<8
    dispatch(f'hl.dsp.send_shortcut({{ mods = "CTRL", key = "{i+1}", window="address:{addr}" }})')
def arrange(ws,wins):
    def set_float(a, on):
        dispatch(f'hl.dsp.window.float({{ action = "{on}", window="address:{a}" }})')
    def tree(items):
        if len(items)==1: return items[0][0]
        for axis in (0,1):
            ordered=sorted(items,key=lambda e:e[1]['at'][axis])
            for i in range(1,len(ordered)):
                l,r=ordered[:i],ordered[i:]
                if max(x['at'][axis]+x['size'][axis] for _,x in l)<=min(x['at'][axis] for _,x in r):
                    return ('rd'[axis],tree(l),tree(r))
        raise AssertionError(items)
    def first(t): return t if isinstance(t,str) else first(t[1])
    def dock(t):
        if isinstance(t,str): return
        d,l,r=t
        dispatch(f'hl.dsp.focus({{window="address:{first(l)}"}})')
        dispatch(f'hl.dsp.layout("preselect {d}")')
        set_float(first(r),'disable'); dock(l); dock(r)
    for a,_ in wins: set_float(a,'enable')
    t=tree(wins); set_float(first(t),'disable'); dock(t)
    for _ in range(14):
        time.sleep(.22)
        live={c['address']:c for c in rows()}
        bad=[(a,e) for a,e in wins if (e['at'],e['size'])!=(live[a]['at'],live[a]['size'])]
        if not bad: return
        for a,e in bad:
            w,h=e['size']
            dispatch(f'hl.dsp.window.resize({{ x = {w}, y = {h}, window="address:{a}" }})')
    time.sleep(.3)
def boot(seq, initial=None):
    global env,hypr
    e=dict(base,WAYLAND_DISPLAY=socket)
    if (compat := S/'wl-weston-compat.so').is_file():
        e['LD_PRELOAD']=str(compat)
    hypr=proc(['Hyprland','--config',str(conf)],e,root/f'hypr-{seq}.log')
    def instance():
        for i in json.loads(run(['hyprctl','instances','-j'],base)):
            if i['pid']==hypr.pid and i['wl_socket']=='wayland-1' and (rt/'wayland-1').is_socket(): return i['instance']
    env=dict(base,WAYLAND_DISPLAY='wayland-1',HYPRLAND_INSTANCE_SIGNATURE=wait(instance))
    for name in (initial or output_names.values()):
        exist=next((m for m in json.loads(hs('monitors','-j')) if m['name']==name),None)
        if exist and not exist['width']:hs('output','remove',name)
        if not exist or not exist['width']:assert hs('output','create','wayland',name)=='ok'
    hs('reload'); time.sleep(.3)
    mons=json.loads(hs('monitors','-j')); print('boot',seq,[(m['name'],m['width'],m['height'],m['x'],m['reserved']) for m in mons],flush=True)
    assert {m['name']:(m['width'],m['height'],m['x']) for m in mons}=={n:(1920,1080,1920*(i-1)) for i,n in output_names.items() if initial is None or n in initial}
    assert not rows()
    return mons
def stop_child(child,nonce):
    if child.poll() is None:
        stop(child.pid,nonce)
        try: child.wait(timeout=10)
        except sp.TimeoutExpired:
            stop(child.pid,nonce,signal.SIGKILL)
            child.wait(timeout=10)
def end_hypr():
    stop_child(hypr,str(conf))
def readj(p):return json.loads(p.read_text())
def positions(c):return (c['workspace'] if isinstance(c['workspace'],int) else c['workspace']['id'],c['monitor'],*c['at'],*c['size'],c['floating'])
def case(mode,number):
    loc=root/f'{mode}-{number}';loc.mkdir(); d=dict(env,XDG_STATE_HOME=str(loc/'state')); data=loc/'state/window-layout'
    state=d['XDG_STATE_HOME']
    stray_ws=4 if mode=='mixed' else 6
    items={1:['f1','f2'],2:['b2','f3','f4','f5'],3:['b3','f6','c3','f7']}
    shapes={1:[(12,12,877,1032),(903,12,1005,1032)],2:[(12,12,941,1032),(967,12,461,509),(1442,12,466,509),(967,535,941,509)],3:[(12,12,941,509),(12,535,466,509),(492,535,461,509),(967,12,941,1032)]}
    pages={}; flags={}; launch_pids={}; old_pids=set()
    for x,key in enumerate(['b2','b3','c3']):
        pages[key]=[]
        for idx in range(x+2):
            f=loc/f'{key}-tab-{idx}.html'; f.write_text(f'<!doctype html><title>{key}-tab-{idx}</title>'); pages[key].append(f.as_uri())
    active={'b2':1,'b3':2,'c3':1}
    if mode=='duplicates':
        pages['b3']=pages['b2']
        active['b3']=active['b2']
    def check_tabs(snapshot):
        return all(any(e.get('tabs')==urls and e.get('active')==active[key] and e['workspace']==int(key[-1]) and e.get('browser_root')==str(loc/('profile-b' if key[0]=='b' else 'profile-c')) for e in snapshot) for key,urls in pages.items())
    def capture():
        probe = dict(d, XDG_STATE_HOME=str(loc/'probe'))
        run([str(script),'freeze','--quiet'],probe)
        return readj(max((loc/'probe/window-layout/freezes').glob('*.json')))['windows']
    try:
        for ws,keys in items.items():
            show_workspace(ws,output_names[ws]); wins=[]
            for key,shape in zip(keys,shapes[ws]):
                if key.startswith('f'):
                    title='wl-'+loc.name+'-'+key; a=['foot','--title='+title,'sh','-c',f'sleep 600 {str(loc)!r} 2>/dev/null || sleep 600 # {loc}']
                    # Keep the child nonce in argv, not in a rewritten exec.
                    a[-1]=f'sleep 600; : {loc}/{key}'
                    p=proc(a,d,loc/'apps.log'); old_pids.add(p.pid); c=wait(lambda:next((c for c in rows() if c['pid']==p.pid and c['title']==title),None))
                else:
                    profile=loc/('profile-'+key[0]); pref=profile/'Default/Preferences'; aspect=key[0]
                    if aspect not in flags:
                        pref.parent.mkdir(parents=True); pref.write_text(json.dumps({'session':{'restore_on_startup':1 if mode!='off' else 5}}))
                        flags[aspect]=[chrome,f'--user-data-dir={profile}','--remote-debugging-port=0','--ozone-platform=wayland','--no-first-run','--no-default-browser-check','--disable-gpu','--disable-breakpad','--disable-crash-reporter','--disable-background-networking','--disable-component-update']
                    p=proc(flags[aspect]+['--new-window',*pages[key]],d,loc/'apps.log')
                    tab_key='b2' if mode=='duplicates' and key=='b3' else key
                    c=wait(lambda:next((c for c in rows() if c['workspace']['id']==ws and c['title'].startswith(tab_key+'-tab-0 - ')),None))
                    assert browser_profile(c['pid']) == str(profile) and c['class'] in ('chromium','chromium-browser'), c
                    old_pids.add(c['pid'])
                    choose_browser_tab(c['address'],active[key],len(pages[key])); wait(lambda:any(r['address']==c['address'] and r['title'].startswith(f'{tab_key}-tab-{active[key]} - ') for r in rows()))
                assert c['workspace']['id']==ws, c
                launch_pids[key]=c['address']; x,y,w,h=shape; wins.append((c['address'],dict(at=[x+(ws-1)*1920,y],size=[w,h],floating=False)))
            arrange(ws,wins)
        expected={k:positions(next(c for c in rows() if c['address']==a)) for k,a in launch_pids.items()}
        print('seed',loc.name,expected,flush=True)
        for ws,keys in items.items():
            want={k:(ws,shape[0]+(ws-1)*1920,*shape[1:],False) for k,shape in zip(keys,shapes[ws])}
            assert {k:(expected[k][0],*expected[k][2:]) for k in keys}==want,(ws,want,expected)
        wait(lambda:check_tabs(capture()),22)
        a=run([str(script),'freeze','--name',loc.name,'--quiet'],d); b=run([str(script),'autosave'],d)
        assert 'froze 10 windows' in a and 'autosaved 10 windows' in b,(a,b)
        freeze,=list((data/'freezes').glob('*.json')); auto,=list((data/'autosaves').glob('*.json'))
        for f in [freeze,auto]:assert check_tabs(readj(f)['windows']) and f.stat().st_mode&0o777==0o600
        saved=readj(freeze)
        for e in saved['windows']:
            if e['class']=='foot':
                key=e['title'].rsplit('-',1)[-1]; e.update(shell_cmd=f'sleep 600; : {loc}/{key}',cwd=str(loc))
            elif mode=='legacy':
                for k in ('tabs','tab_titles','active','browser_profile','browser_root'):e.pop(k,None)
                # Old freezes based on a normal profile startup have no explicit window URLs.
                e['cmd']=[arg for arg in e['cmd'] if arg!='--new-window' and not arg.startswith('file:')]
        if mode in ('legacy','mixed'):
            if mode=='mixed':
                addr=launch_pids['b2']
                dispatch(f'hl.dsp.window.close({{window="address:{addr}"}})')
                wait(lambda:not any(c['address']==addr for c in rows()))
            # Browser-owned journal contains one extra window not present in the old freeze.
            extra=loc/'extra.html';extra.write_text('<title>legacy-extra</title>'); proc(flags['b']+['--new-window',extra.as_uri()],d,loc/'apps.log').wait(timeout=12);wait(lambda:any(c['title'].startswith('legacy-extra - ') for c in rows())); time.sleep(3)
        freeze.write_text(json.dumps(saved))
        for pid in old_pids:stop(pid,str(loc))
        wait(lambda:not rows(),12); reap(loc)
        assert not live_nonce(loc)
        end_hypr(); boot(loc.name)
        d=dict(env,XDG_STATE_HOME=state)
        if mode=='mixed': d['WL_STRAY_WS']='2'  # unsafe override must fall back to the lowest safe workspace
        no=run([str(script),'login'],dict(d,WL_CLICK='no'))
        assert no=='offered a thaw' and (data/'pending-thaw').exists() and readj(data/'status.json')['missing']==10 and not (data/'last-thaw.json').exists() and not rows(),no
        t0=time.monotonic(); wall=time.time(); yes=run([str(script),'login'],dict(d,WL_CLICK='yes')); elapsed=time.monotonic()-t0
        report=readj(data/'last-thaw.json'); now=rows();
        def identify(c):
            if c['class']=='foot':
                arg=cmdline(c['pid']).decode().replace('\0',' ')
                return next((k for k in launch_pids if k.startswith('f') and f'{loc}/{k}' in arg),'unknown-foot')
            if mode=='duplicates' and c['title'].startswith('b2-tab-'):
                return 'b'+str(c['workspace']['id'])
            return next((key for key in pages if c['title'].startswith(key+'-tab-')), c['title'])
        actual={identify(c):positions(c) for c in now if c['workspace']['id']!=stray_ws}; stray=[c for c in now if c['workspace']['id']==stray_ws]
        try:tabs=bool(wait(lambda:check_tabs(capture()),12))
        except AssertionError:tabs=False
        status=readj(data/'status.json'); errors = set(expected)^set(actual) | {k for k in expected.keys()&actual.keys() if expected[k]!=actual[k]}
        scoped=[c for c in now if c['workspace']['id'] in (1,2,3)]
        for c in now:
            if c['class'] != 'foot':
                assert c['class'] in ('chromium','chromium-browser')
                assert browser_profile(c['pid']) in {str(loc/'profile-b'),str(loc/'profile-c')}
        # Monitor IDs may be recreated; boot creates outputs in a fixed order.
        honesty=(wall<=report['at']<=time.time() and len(report['items'])==10 and sum(e['state']=='reopened' for e in report['items'])==len(scoped) and report['strays']==([dict(workspace=stray_ws,count=len(stray))] if stray else []) and all((report['layout'][str(ws)]['state']=='exact')==not_off(ws,errors,expected) for ws in items))
        log=(data/'restore.log').read_text(); result=dict(case=mode,cycle=number,seconds=round(elapsed,2),geometry=10-len(errors), errors=sorted(errors),exact_report={k:v['state'] for k,v in report['layout'].items()},tabs=tabs,strays=[c['title'] for c in stray],reused=log.count('reused browser startup window'),explicit=log.count('opened explicit browser window'),reopened=sum(e['state']=='reopened' for e in report['items']),honest=honesty,pending_after=status['pending'],no_click=True,fresh_pids=not any(c['pid'] in old_pids for c in now),message=yes)
        assert (result['reused'],result['explicit']) == {'off':(0,3),'mixed':(2,1)}.get(mode,(3,0)), result
        result['pass']=not errors and tabs and honesty and len(scoped)==10 and result['fresh_pids'] and not status['pending'] and ([c['title'].split(' - ')[0] for c in stray]==['legacy-extra'] and not stray[0]['floating'] if mode in ('legacy','mixed') else not stray)
        (loc/'result.json').write_text(json.dumps(result)); print('RESULT',json.dumps(result),flush=True)
        if errors:print('actual',actual,flush=True)
        assert result['pass'], result
    finally:reap(loc)
def not_off(ws,errors,expected):return not any(k in expected and expected[k][0]==ws for k in errors)
def live_nonce(loc):
    # Identify only this case's process via its own argv. Reap resumed shell children
    # through their foot/PTYS and Chromium children through their own profile flags.
    return [(int(p.name),c) for p in P('/proc').iterdir() if p.name.isdigit() and (c:=cmdline(p.name)) and str(loc).encode() in c and (c.startswith(b'/usr/lib/chromium/') or c.startswith((b'foot\0',b'sh\0',b'bash\0',b'/bin/sh\0',b'/bin/bash\0')))]
def reap(loc):
    for sig in (signal.SIGTERM,signal.SIGKILL):
        for pid,_ in live_nonce(loc):stop(pid,str(loc),sig)
        for _ in range(15):
            if not live_nonce(loc):return
            time.sleep(.15)
    assert not live_nonce(loc),live_nonce(loc)

def call(args, e, timeout=45):
    guard(e)
    p = sp.run(args, env=e, text=True, capture_output=True, timeout=timeout)
    print('$',shlex.join(map(str,args)), 'exit', p.returncode, flush=True)
    if p.stderr: print(p.stderr, end='', flush=True)
    assert not p.returncode, p.stdout
    return p.stdout


def monitor_rows():
    return json.loads(hs('monitors','-j'))


def geo(c):
    names = {m['id']:m['name'] for m in monitor_rows()}
    return c['workspace']['id'], names[c['monitor']], c['at'], c['size'], c['floating']


def feature(mode):
    loc=root/('feature-'+mode); loc.mkdir()
    alias=loc/'window-layout'; alias.symlink_to(script)
    state=loc/'state'; notify_log=loc/'notify.jsonl'
    d=dict(env,XDG_STATE_HOME=str(state),WL_NOTIFY_LOG=str(notify_log))
    data=state/'window-layout'
    def foot(n):
        name=f'{loc.name}-term-{n}'
        command=f'sleep 600; : {loc}/foot-{n}'
        p=proc(['foot','--title='+name,'--working-directory='+str(loc),'bash','--norc','-i'],d,loc/'apps.log')
        seeded=wait(lambda:next((c for c in rows() if c['pid']==p.pid and c['title']==name),None))
        return p,seeded,command
    seed_pids=[]; job=None
    try:
        seed={}
        for n,name in output_names.items():
            ws=next((r for r in json.loads(hs('workspaces','-j')) if r['id']==n), None)
            if ws and ws['monitor']!=name:
                assert hs('dispatch',f'hl.dsp.workspace.move({{workspace = "{n}", monitor = "{name}"}})')=='ok'
            assert hs('dispatch',f'hl.dsp.focus({{monitor = "{name}"}})')=='ok'
            assert hs('dispatch',f'hl.dsp.focus({{workspace = "{n}"}})')=='ok'
            p,c,cmd=foot(n); seed_pids.append(p)
            assert str(loc).encode() in cmdline(p.pid), f'unsafe seed process: no nonce in {p.pid}'
            assert c['workspace']['id']==n and geo(c)[1]==name, (geo(c),n,name)
            seed[n]=(geo(c),cmd)
        message=call([str(alias),'freeze','--name',mode,'--quiet'],d)
        assert 'froze 3 windows' in message,message
        f,=list((data/'freezes').glob('*.json'))
        freeze=readj(f)
        for e in freeze['windows']:
            n=e['workspace']; e.update(cwd=str(loc),shell_cmd=seed[n][1]); assert [e[k] for k in ('at','size','floating')]==list(seed[n][0][2:])
        f.write_text(json.dumps(freeze))
        for p in seed_pids: stop(p.pid,str(loc));p.wait(timeout=10)
        wait(lambda:not rows()); reap(loc)
        end_hypr(); boot(mode, ['WAYLAND-1'] if mode!='parity' else None)
        d.update(env); d.update(XDG_STATE_HOME=str(state),WL_NOTIFY_LOG=str(notify_log))
        if mode=='parity':
            def unchanged():
                return ({str(p): (p.read_bytes(),p.stat().st_mtime_ns) for p in data.rglob('*') if p.is_file()},
                        hs('clients','-j'),hs('getoption','animations:enabled'))
            before=unchanged()
            raw=call([str(alias),'thaw','--dry-run','--json','--file',str(f),'--ws','1,3'],d)
            print(raw, end=''); report=json.loads(raw); assert unchanged()==before and not rows()
            assert not report['warnings'] and len(report['windows'])==2
            # Put an unrelated client on the excluded workspace after preview.
            show_workspace(2,output_names[2]); sentinel,client,_=foot(22)
            seed_pids.append(sentinel)
            assert client['workspace']['id']==2
            other=lambda: [(c['address'], c['pid'], c['at'], c['size'], c['floating']) for c in rows() if c['workspace']['id']==2]
            excluded=other()
            result=call([str(alias),'thaw','--file',str(f),'--ws','1,3','--quiet'],d)
            print(result,end=''); assert 'reopened 2' in result
            actual=[c for c in rows() if c['workspace']['id']!=2]; assert len(actual)==2 and {c['workspace']['id'] for c in actual}=={1,3}
            assert other()==excluded
            for item in report['windows']:
                assert item['action']=='will_relaunch'
                n=item['workspace']; c,= [c for c in actual if c['workspace']['id']==n]
                assert geo(c)==seed[n][0],(geo(c),seed[n])
                argv=cmdline(c['pid']).decode().rstrip('\0').split('\0')
                assert argv==item['launch']['argv'],(argv,item)
                print('argv and exact geometry match',n,geo(c),shlex.join(argv),flush=True)
            assert {r['state'] for r in readj(data/'last-thaw.json')['items']}=={'reopened'}
            print('PARITY PASS 2/2 exact geometry and exact argv; dry-run files, clients and animation unchanged; excluded client unchanged',flush=True)
            # A one-pixel shift cannot be obtained for the only tiled window of a workspace.
            live=next(c for c in actual if c['workspace']['id']==3)
            stop(live['pid'],str(loc)); wait(lambda:not any(c['pid']==live['pid'] for c in rows()))
            bad=next(e for e in freeze['windows'] if e['workspace']==3); bad['at'][0]+=1
            f.write_text(json.dumps(freeze))
            result=call([str(alias),'thaw','--file',str(f),'--ws','3','--quiet'],d)
            retry=readj(data/'last-thaw.json')['layout']['3']
            assert retry==dict(state='off',retried=True,different=1,extra_tiled=0,missing=0),retry
            assert (data/'restore.log').read_text().count('retrying once')==1 and 'layout off on workspace 3' in result
            print('RETRY PASS impossible geometry reported off after exactly one retry',retry,flush=True)
        else:
            d['WL_CLICK']='yes' if mode=='late' else 'no'
            start=time.monotonic()
            guard(d)
            job=proc([str(alias),'login'],d,loc/'login.log')
            if mode=='late':
                time.sleep(max(0,start+8-time.monotonic()))
            assert not rows() and not notify_log.exists() and not (data/'pending-thaw').exists()
            created=None
            for name in (('HDMI-A-1','DP-3') if mode=='late' else ('HDMI-A-1',)):
                assert hs('output','create','wayland',name)=='ok'
                wait(lambda:next((m for m in monitor_rows() if m['name']==name and m['width']==1920),None))
            created=time.monotonic()
            print('attached at',round(created-start,3), 'monitors', [(m['name'],m['x']) for m in monitor_rows()],flush=True)
            hs('reload')
            rc=job.wait(timeout=105 if mode=='cap' else 45)
            elapsed=time.monotonic()-start
            print('$',str(alias),'login exit',rc,'in',round(elapsed,3),'s',flush=True)
            text=(loc/'login.log').read_text();print(text,end='');assert rc==0
            events=[json.loads(x) for x in notify_log.read_text().splitlines()]
            assert len(events)==1; event=events[0]; print('notification',event,flush=True)
            if mode=='late':
                assert 1.95 <= event['at']-created <= 3.5 and event['at']-start >= 9.95 and 'Missing monitors' not in event['argv'][-1]
                print('notification after attachment',round(event['at']-created,3),'s',flush=True)
                assert 'reopened 3' in text and not (data/'pending-thaw').exists()
                assert {c['workspace']['id']:geo(c) for c in rows()}=={n:item[0] for n,item in seed.items()}
                assert all(v['state']=='exact' for v in readj(data/'last-thaw.json')['layout'].values())
                print('LATE PASS 3/3 exact geometry after click',flush=True)
            else:
                assert 89.9 <= event['at']-start <= 95 and 'missing monitors: DP-3' in text and 'Missing monitors: DP-3.' in event['argv'][-1]
                assert 'offered a thaw' in text and not rows() and (data/'pending-thaw').exists() and not (data/'last-thaw.json').exists()
                print('CAP PASS bounded wait; DP-3 logged and notified; no thaw on dismiss',flush=True)
    finally:
        if job and job.poll() is None: stop(job.pid,str(alias));job.wait(timeout=10)
        for p in seed_pids:
            if p.poll() is None: stop(p.pid,str(loc));p.wait(timeout=10)
        reap(loc)


SUITES=[
  ("ws3-like",[([12,12],[977,605]),([12,631],[473,413]),([499,631],[490,413]),([1003,12],[905,1032])],
     [("close full-height right",[[1003,12]]),("close bottom-left",[[12,631]]),("close bottom-right",[[499,631]]),
      ("close top-left big",[[12,12]]),("close big + right",[[12,12],[1003,12]]),("close all three left",[[12,12],[12,631],[499,631]]),("REBOOT: close all",[[12,12],[12,631],[499,631],[1003,12]])]),
  ("ws2-like",[([12,12],[941,1032]),([967,12],[941,509]),([967,535],[941,509])],
     [("close left full",[[12,12]]),("close top-right",[[967,12]]),("close bottom-right",[[967,535]]),("close both right",[[967,12],[967,535]]),("REBOOT: close all",[[12,12],[967,12],[967,535]])]),
  ("5-window deep",[([12,12],[941,1032]),([967,12],[941,509]),([967,535],[460,509]),([1441,535],[467,250]),([1441,799],[467,245])],
     [("close left full",[[12,12]]),("close top-right",[[967,12]]),("close mid-bottom",[[967,535]]),("close tiny corner",[[1441,799]]),
      ("close tiny top",[[1441,535]]),("REBOOT: close all",[[12,12],[967,12],[967,535],[1441,535],[1441,799]])]),
]


def overflow():
    loc=root/'overflow'; loc.mkdir()
    d=dict(env,XDG_STATE_HOME=str(loc/'state'))
    data=loc/'state/window-layout'
    title='wanted-'+loc.name
    app='wl-overflow'
    def command(name):
        return ['foot', '--app-id='+app, '--title='+name, 'sh', '-c', f'sleep 600; : {loc}/{name}']
    launcher=loc/'launch'
    launcher.write_text('#!/bin/sh\n'+''.join(shlex.join(command(name))+' &\n' for name in (title,'overflow-a','overflow-b'))+'wait\n')
    launcher.chmod(0o700)
    try:
        show_workspace(2,output_names[2])
        seed=proc(command(title),d,loc/'apps.log')
        wait(lambda:any(c['pid']==seed.pid and c['workspace']['id']==2 for c in rows()))
        call([str(script),'freeze','--quiet'],d)
        freeze,=(data/'freezes').glob('*.json')
        snap=readj(freeze)
        snap['windows'][0]['cmd']=[str(launcher)]
        freeze.write_text(json.dumps(snap))
        stop_child(seed,str(loc)); wait(lambda:not rows())
        call([str(script),'thaw'],d)
        result={c['title']:c['workspace']['id'] for c in rows() if c['class']==app}
        assert result=={title:2,'overflow-a':6,'overflow-b':6},result
        assert readj(data/'last-thaw.json')['strays']==[dict(workspace=6,count=2)]
        print('overflow: assigned one; parked two',flush=True)
    finally:
        reap(loc)


def tab_switch():
    loc=root/'tab-switch'; loc.mkdir()
    d=dict(env,XDG_STATE_HOME=str(loc/'state'))
    data=loc/'state/window-layout'
    profile=loc/'chromium'
    pages=[]
    for title in ('tab-switch-first','tab-switch-second'):
        page=loc/(title+'.html')
        page.write_text('<title>'+title+'</title>')
        pages.append(page.as_uri())
    try:
        show_workspace(3,output_names[3])
        proc([chrome,f'--user-data-dir={profile}','--remote-debugging-port=0',
              '--ozone-platform=wayland','--no-first-run','--no-default-browser-check',
              '--disable-gpu','--disable-breakpad','--disable-crash-reporter',
              '--disable-background-networking','--disable-component-update','--new-window',*pages],d,loc/'apps.log')
        before=wait(lambda:next((c for c in rows() if c['title'].startswith('tab-switch-first - ')),None))
        assert before['class'] in ('chromium','chromium-browser') and browser_profile(before['pid'])==str(profile)
        assert before['workspace']['id']==3 and len(rows())==1
        call([str(script),'freeze','--quiet'],d)
        freeze,=(data/'freezes').glob('*.json')
        saved=readj(freeze)
        assert saved['hyprland_instance']==d['HYPRLAND_INSTANCE_SIGNATURE']
        assert [(w['pid'],w['address'],w['title']) for w in saved['windows']]==[(before['pid'],before['address'],before['title'])]
        choose_browser_tab(before['address'],1,2)
        switched=wait(lambda:next((c for c in rows() if c['title'].startswith('tab-switch-second - ')),None))
        assert (switched['pid'],switched['address'])==(before['pid'],before['address'])
        plan=json.loads(call([str(script),'thaw','--dry-run','--json'],d))
        assert [w['action'] for w in plan['windows']]==['already_open'],plan
        call([str(script),'thaw'],d)
        assert [(w['pid'],w['address'],w['title']) for w in rows()]==[(switched['pid'],switched['address'],switched['title'])]
        items=readj(data/'last-thaw.json')['items']
        assert [w['state'] for w in items]==['open'],items
        print('tab-switch: already_open; one Chromium window, original PID/address, switched title unchanged',flush=True)
    finally:
        reap(loc)


def warm_race():
    loc=root/'warm-race'; loc.mkdir()
    d=dict(env,XDG_STATE_HOME=str(loc/'state'))
    data=loc/'state/window-layout'
    app='wl-warm-race'
    marker=loc/'started'
    def argv(title, app_id):
        return ['foot', '--app-id='+app_id, '--title='+title, 'sh', '-c', f'sleep 600; : {loc}/{title}']
    launcher=loc/'launch'
    launcher.write_text('#!/bin/sh\n: > '+shlex.quote(str(marker))+'\nsleep 2\nexec '+shlex.join(argv('warm-wanted',app))+'\n')
    launcher.chmod(0o700)
    job=None
    try:
        show_workspace(2,output_names[2])
        keep=proc(argv('warm-retained','foot'),d,loc/'apps.log')
        wanted=proc(argv('warm-wanted',app),d,loc/'apps.log')
        wait(lambda:all(any(c['pid']==pid and c['workspace']['id']==2 for c in rows()) for pid in (keep.pid,wanted.pid)))
        call([str(script),'freeze','--quiet'],d)
        freeze,=(data/'freezes').glob('*.json')
        snap=readj(freeze)
        next(w for w in snap['windows'] if w['class']==app)['cmd']=[str(launcher)]
        freeze.write_text(json.dumps(snap))
        stop_child(wanted,str(loc)); wait(lambda:len(rows())==1)
        guard(d)
        job=proc([str(script),'--state-dir',str(data),'thaw','--ws','2'],d,loc/'thaw.log')
        wait(marker.is_file)
        unrelated=proc(argv('warm-unrelated',app),d,loc/'apps.log')
        seen=wait(lambda:next((c for c in rows() if c['pid']==unrelated.pid),None))
        assert seen['workspace']['id']==6,seen
        assert job.wait(timeout=30)==0,(loc/'thaw.log').read_text()
        actual={c['title']:c['workspace']['id'] for c in rows()}
        assert actual=={'warm-unrelated':6,'warm-wanted':2,'warm-retained':2},actual
        assert not readj(data/'last-thaw.json')['strays']
        print('warm race: moved only the spawned window; unrelated arrival remained on ws6',flush=True)
    finally:
        try:
            if job is not None:
                stop_child(job,str(loc))
        finally:
            reap(loc)


def sample_thaw(argv, env, loc, snapshot, retained, label):
    guard(env)
    assert retained, 'fixture must have at least one already-correct tile'
    name='warm-'+label.replace(' ','-')
    job=proc(argv,env,loc/(name+'.log'))
    start=time.monotonic(); count=0; violations=[]; last=start; gap=0
    try:
        with (loc/(name+'.jsonl')).open('w') as trace:
            while True:
                now=time.monotonic(); gap=max(gap,now-last); last=now
                current={c['address']:positions(c) for c in rows() if c['address'] in retained}
                print(json.dumps({'elapsed':now-start,'retained':current}),file=trace)
                count+=1
                if current!=retained: violations.append((now-start,current))
                if job.poll() is not None: break
                assert now-start<45, 'warm thaw timed out'
                time.sleep(.005)
        assert job.returncode==0, job.returncode
        assert count>=10 and not violations, (count,violations[:4])
        print('WARM',label,'geometry unchanged',len(retained),'tiles',count,
              'samples; max sample gap ms',round(gap*1000,2),flush=True)
        return (loc/(name+'.log')).read_text().strip()
    finally:
        if job.poll() is None: stop(job.pid,str(snapshot));job.wait(timeout=10)


def ws5_scenarios():
    loc=root/'ws5'; loc.mkdir()
    d=dict(env,XDG_STATE_HOME=str(loc/'state'))
    data=loc/'state/window-layout'
    def views(): return {m['name']:m['activeWorkspace']['id'] for m in json.loads(hs('monitors','-j'))}
    def saved_shape(): return sorted((c['at'],c['size'],c['floating']) for c in rows() if c['workspace']['id']==5)
    def key(c):
        return next((a.rsplit('/',1)[-1] for a in cmdline(c['pid']).decode().split('\0') if a.startswith('--working-directory='+str(loc)+'/')),c['title'])
    original=views()
    total=0
    failures=[]
    # Seed each case independently: one wrong restore must not contaminate the next.
    trials=[(name,shape,[case]) for name,shape,cases in SUITES for case in cases]
    trials.append(('rollback',SUITES[1][1],[SUITES[1][2][0]]))
    for name,shape,cases in trials:
        try:
            show_workspace(5,'HDMI-A-1'); wins=[]
            for i,(at,size) in enumerate(shape):
                title=f'{loc.name}-{i}'; slot=loc/title;slot.mkdir(exist_ok=True)
                p=proc(['foot','--title='+title,'--working-directory='+str(slot),'bash','--norc','-i'],d,loc/'apps.log')
                c=wait(lambda:next((w for w in rows() if w['pid']==p.pid and w['title']==title),None))
                assert c['workspace']['id']==5
                wins.append((c['address'],dict(at=at, size=size, floating=False)))
            arrange(5,wins)
            target=sorted((at,size,False) for at,size in shape)
            assert saved_shape()==target,(saved_shape(),target)
            run([str(script),'freeze','--quiet'],d)
            snapshot=max((data/'freezes').glob('*.json')); fixture=readj(snapshot)
            for e in fixture['windows']:
                title=e['title']; e['cwd']=str(loc/title)
                # Make the collapsed root impossible after detaching a sibling.
                if name=='rollback': e['at'][0]+=1
            snapshot.write_text(json.dumps(fixture))
            show_workspace(original['HDMI-A-1'],'HDMI-A-1')
            for label,closeat in cases:
                before={key(c):c['pid'] for c in rows() if c['workspace']['id']==5 and c['at'] not in closeat}
                foreign=[c for c in rows() if c['workspace']['id']!=5]
                priorviews=views()
                previous=[c for c in rows() if c['workspace']['id']==5 and c['at'] in closeat]
                for c in previous: stop(c['pid'],str(loc))
                wait(lambda: not any(c['pid'] in {p['pid'] for p in previous} for c in rows()))
                argv=[str(script),'thaw','--file',str(snapshot),'--ws','5','--quiet']
                if label in ('close top-left big','close tiny corner'):
                    exact={e['title']:positions(e) for e in fixture['windows']}
                    retained={c['address']:positions(c) for c in rows()
                              if key(c) in before and positions(c)==exact[key(c)]}
                    try:message=sample_thaw(argv,d,loc,snapshot,retained,label)
                    except AssertionError as err:
                        print('SAMPLE FAILURE',label,err);failures.append((name,label));break
                else:
                    message=run(argv,d)
                current={key(c):c['pid'] for c in rows() if c['workspace']['id']==5}
                report=readj(data/'last-thaw.json')
                if name=='rollback':
                    assert 'collapsed bounds differ' in (data/'restore.log').read_text()
                    assert report['layout']['5']['state']=='off' and views()==priorviews
                    assert {key(c):c['pid'] for c in rows() if not c['floating'] and key(c) in before}==before
                    print('ROLLBACK PASS retained clients tiled after impossible root')
                    continue
                ok=(saved_shape()==target and len(current)==len(shape) and f'reopened {len(previous)}' in message and
                    all(current.get(k)==v for k,v in before.items()) and views()==priorviews and
                    [c for c in rows() if c['workspace']['id']!=5]==foreign and report['layout']['5']['state']=='exact' and not report['strays'])
                print('WS5',name,label,ok,message,flush=True)
                if not ok:
                    print('expected',target,'observed',saved_shape(),'report',report,flush=True)
                    failures.append((name,label))
                    break
                total+=1
                live={key(c):c for c in rows() if c['workspace']['id']==5}
                assert all(positions(live[e['title']])==positions(e) for e in fixture['windows'])
        finally:
            reap(loc);wait(lambda:not rows())
    print(f'PASSED {total}/18')
    assert total==18 and not failures, failures

def compatibility():
    loc=root/'compat';loc.mkdir()
    d=dict(env,XDG_STATE_HOME=str(loc/'state'))
    data=loc/'state/window-layout'; data.mkdir(parents=True)
    real=P.home()/'.local/state/window-layout'
    py=P(os.environ.get('WL_PYTHON_REFERENCE', P.home()/'.local/bin/window-layout'))
    alias=loc/'window-layout'; alias.symlink_to(script)
    for name in ('freezes','autosaves'):
        shutil.copytree(real/name,data/name)
    for name in ('current','undo.json','pending-thaw','last-thaw.json'):
        if (real/name).is_file():
            # Rebase only stored absolute paths; don't copy the owner's live status.
            (data/name).write_text((real/name).read_text().replace(str(real),str(data)))
    expected_sources={k:len(list((data/k).glob('*.json'))) for k in ('freezes','autosaves')}
    assert all(expected_sources.values()), expected_sources
    rust=lambda *args:run([str(alias),*map(str,args)],d)
    guard(d)
    baseline=json.loads(run([str(py),'status'],d)); inode=(data/'status.json').stat().st_ino
    ours=json.loads(rust('status','--quiet'))
    assert ours==baseline, [k for k in ours.keys()|baseline.keys() if ours.get(k)!=baseline.get(k)]
    assert all(len(ours[k])==n for k,n in expected_sources.items()),expected_sources
    assert readj(data/'status.json')==baseline and (data/'status.json').stat().st_ino==inode
    print('STATUS parity all keys and values, inode unchanged; snapshots read',expected_sources,flush=True)
    chosen=next(P(row['file']) for row in ours['autosaves'] if not row['current'])
    prev=ours['source']['file']
    assert 'Thaw now uses' in rust('use',chosen,'--quiet')
    assert readj(data/'status.json')['source']['file']==str(chosen)
    assert rust('undo','--quiet')=='switched back' and readj(data/'status.json')['source']['file']==prev
    assert rust('name',chosen,'  alias   name  ','--quiet')=='named it “alias name”'
    assert readj(chosen)['name']=='alias name'
    assert rust('name',chosen,'','--quiet')=='name removed' and 'name' not in readj(chosen)
    (data/'pending-thaw').touch()
    assert json.loads(rust('status','--quiet'))['pending']
    assert rust('seen','--quiet')=='' and not (data/'pending-thaw').exists() and not readj(data/'status.json')['pending']
    # The real copied freezes are never eligible for a mutating thaw test.
    show_workspace(1,'HDMI-A-1')
    try:
        title='ql-alias'; cmd=f'sleep 600; : {loc}/alias'
        p=proc(['foot','--title='+title,'bash','-c',cmd],d,loc/'apps.log')
        c=wait(lambda:next((w for w in rows() if w['pid']==p.pid and w['title']==title),None))
        assert c['workspace']['id']==1
        assert rust('freeze','--quiet')=='❄ froze 1 windows'
        selected=P(readj(data/'status.json')['source']['file'])
        assert readj(selected)['windows'][0]['title']==title
        assert 'already open' in rust('thaw','--ws','1','--quiet')
        assert 'already open' in rust('thaw','--quiet')
        assert 'removed the' in rust('undo','--quiet') and not selected.exists()
    finally:
        reap(loc)
    print('ALIAS UI verbs passed: freeze, thaw --ws, use, name (including empty name), undo, seen, status',flush=True)

socket='wl-parent-'+str(os.getpid()); w=S/'wl-weston/usr'; ww=w/'lib/libweston-15'
names=['headless-backend.so','gl-renderer.so','vulkan-renderer.so']; we=dict(base,WESTON_MODULE_MAP=';'.join(f'{n}={ww/n}' for n in names),LD_LIBRARY_PATH=f'{w}/lib/weston:{w}/lib')
west=hypr=None
try:
    west=proc([str(w/'bin/weston'),'--no-config','--backend=headless','--renderer=gl','--fake-seat',f'--shell={w}/lib/weston/kiosk-shell.so','--width=1920','--height=1080',f'--socket={socket}'],we,root/'weston.log')
    wait(lambda:(rt/socket).is_socket());boot('initial')
    cases=[(a,i) for i in range(1,4) for a in ['on','off']]+[('legacy',1)]
    if sys.argv[1:] and sys.argv[1] in ('parity','late','cap','ws5','compat','overflow','warm-race','tab-switch'):
        for index,mode in enumerate(sys.argv[1:]):
            if index: end_hypr(); boot('reset-'+mode)
            if mode=='ws5': ws5_scenarios()
            elif mode=='compat': compatibility()
            elif mode=='overflow': overflow()
            elif mode=='warm-race': warm_race()
            elif mode=='tab-switch': tab_switch()
            else: feature(mode)
            assert not rows(),rows()
        cases=[]
    elif sys.argv[1:]:cases=[(sys.argv[1],int(sys.argv[2]))]
    failures=[]
    for a,i in cases:
        try:case(a,i)
        except Exception:
            traceback.print_exc(); failures.append((a,i))
        assert not rows(),rows()
    assert not failures, failures
finally:
    try:
        if hypr and hypr.poll() is None:end_hypr()
    finally:
        try:
            if west: stop_child(west,'--socket='+socket)
        finally: short.unlink()
    if raw:=os.environ.get('WL_EVIDENCE_DIR'):
        durable=P(raw).resolve()/root.name
        durable.mkdir(mode=0o700)
        for file in root.rglob('*'):
            if file.is_file() and not file.is_symlink() and file.suffix in {'.log','.jsonl'} and not file.is_relative_to(rt):
                target=durable/file.relative_to(root);target.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(file,target)
        print('durable logs',durable,flush=True)
    print('compositors stopped', west.poll() if west else None, hypr.poll() if hypr else None,flush=True)