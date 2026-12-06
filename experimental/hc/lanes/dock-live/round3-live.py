import hashlib,json,os,shutil,subprocess,time
from pathlib import Path
REPO=Path(__file__).resolve().parents[4]
ROOT=Path(os.environ['ND_HC_ROOT']).resolve()
assert str(ROOT).startswith('/private/tmp/') or str(ROOT).startswith('/tmp/')
HCX=REPO/'experimental/hc/spike/hcx'
OUT=ROOT/'evidence';OUT.mkdir(exist_ok=True)
env={'ND_HC_ROOT':str(ROOT),'ND_HC_SESSION':os.environ.get('ND_HC_SESSION','nd-dock3'),'PATH':'/usr/bin:/bin'}
records=[]
def cmd(*args,ok=True):
 p=subprocess.run([str(HCX),*map(str,args)],env=env,capture_output=True,text=True,timeout=90)
 records.append(dict(args=list(map(str,args)),code=p.returncode,stdout=p.stdout,stderr=p.stderr));(OUT/'commands.json').write_text(json.dumps(records,indent=2))
 if ok: assert p.returncode==0,(args,p.returncode,p.stdout,p.stderr)
 return p
def app(command,args=None):return json.loads(cmd('--app','do',command,json.dumps(args or {})).stdout)
def status():return json.loads(cmd('--app','status').stdout)
def wait_layout(name):
 for _ in range(100):
  current=status()
  if current['layout']==name and not current['errors']:return current
  time.sleep(.1)
 raise AssertionError(('layout not applied',name,current))
def nd(*args,ok=True):return cmd('--exec','/usr/bin/env','HERDR_APP_BIN_PATH='+str(ROOT/'Herdr.app/Contents/MacOS/Herdr'),str(REPO/'target/debug/namedrop'),*args,ok=ok)
def dock(*args):return json.loads(nd('--json','hc','dock',*args).stdout)['data']
release=ROOT/'release'
assert not release.exists()
release.mkdir()
for name in ['scripts','integrations']:shutil.copytree(REPO/name,release/name)
for name in ['runtime.json','herdr-plugin.toml']:shutil.copyfile(REPO/name,release/name)
(release/'bin').mkdir();shutil.copyfile(REPO/'target/debug/namedrop',release/'bin/namedrop');(release/'bin/namedrop').chmod(0o755)
process=None;core=False;checks={}
try:
 cmd('server','start');core=True
 initial=cmd('--exec','sh',release/'scripts/install.sh','--host','hc','--yes')
 assert 'click Dock on the right' in initial.stdout
 (OUT/'install.txt').write_text(initial.stdout)
 cmd('--app','check',ROOT/'app-home/mods/namedrop')
 log=(OUT/'app.log').open('w')
 process=subprocess.Popen([str(HCX),'--app'],env=env,stdout=log,stderr=log)
 for _ in range(150):
  if cmd('--app','status',ok=False).returncode==0:break
  if process.poll() is not None:raise AssertionError(('app exited',process.returncode,(OUT/'app.log').read_text()))
  time.sleep(.2)
 else:raise AssertionError('app failed to start')
 space=app('space.new',{'name':'Dock review','folder':str(ROOT/'work')})
 app('overlay.close',{'id':'frame-welcome'})
 floating={'id':'float-root','type':'row','children':[{'id':'body','type':'block','content':{'tab':'active'}}],'floating':[{'id':'foreign-float','edge':'right','align':'center','content':{'mod':'namedrop'}}]}
 fpath=ROOT/'app-home/layouts/floating-proof.json';fpath.write_text(json.dumps(floating))
 app('layout.switch',{'name':'floating-proof'});wait_layout('floating-proof');time.sleep(.6)
 floating_before=fpath.read_bytes()
 foreign_undock=dock('--undock');assert not foreign_undock['changed'] and foreign_undock['docked']
 foreign_install=dock('--personal-only');assert not foreign_install['changed'] and foreign_install['docked']
 assert json.loads((ROOT/'app-home/.namedrop-dock.json').read_text())['undocked']
 assert fpath.read_bytes()==floating_before
 checks['foreign_floating_intent']={'undock':foreign_undock,'installer_check':foreign_install,'intent_preserved':True,'bytes_unchanged':True}
 app('layout.switch',{'name':'main'});wait_layout('main')
 shipped=(ROOT/'app-home/layouts/main.json').read_bytes()
 noop=dock('--undock');assert not noop['changed'] and noop['message']=='Nothing to undock' and 'hint' not in noop
 personal=dock('--personal-only');assert not personal['changed'] and not personal['docked']
 first=dock();assert first['docked'] and first['changed'];name=first['layout'];wait_layout(name)
 journal=json.loads((ROOT/'app-home/.namedrop-dock.json').read_text())
 before=journal['layouts'][name]['before'].encode();path=ROOT/f'app-home/layouts/{name}.json';docked_bytes=path.read_bytes();mode=path.stat().st_mode&0o777
 repeat=dock();assert not repeat['changed'] and path.read_bytes()==docked_bytes
 app('layout.switch',{'name':'main'});wait_layout('main');reused=dock();assert reused['layout']==name and not reused['changed'];wait_layout(name)
 assert not (ROOT/'app-home/layouts/main-namedrop-2.json').exists()
 assert json.loads(cmd('--app','do','namedrop.ping').stdout)['ok']
 undone=dock('--undock');assert undone['changed'];time.sleep(.6)
 assert path.read_bytes()==before
 assert path.stat().st_mode&0o777==mode
 assert (ROOT/'app-home/layouts/main.json').read_bytes()==shipped
 checks['shipped_clone_reuse_byte_restore']={'first':first,'repeat':repeat,'reuse':reused,'undock':undone,'original_sha256':hashlib.sha256(before).hexdigest(),'restored_sha256':hashlib.sha256(path.read_bytes()).hexdigest(),'mode':oct(mode),'shipped_unchanged':True}
 repair=cmd('--exec','sh',release/'scripts/install.sh','--host','hc','--yes');assert 'Automatic docking remains disabled by your choice' in repair.stdout
 assert path.read_bytes()==before
 (OUT/'repair-after-undock.txt').write_text(repair.stdout)
 shown=dock();assert shown['docked'];time.sleep(.6)
 repair=cmd('--exec','sh',release/'scripts/install.sh','--host','hc','--yes');assert f'Namedrop is docked in layout {name}.' in repair.stdout and 'namedrop hc dock --undock' in repair.stdout
 (OUT/'repair-docked.txt').write_text(repair.stdout)
 checks['installer_intent']={'kept_undocked':True,'explicit_redock':shown,'visible_announcement':True}
 owned=json.loads(path.read_text())['children'][-1]
 assert owned['id']=='namedrop-owned-dock'
 hidden={'id':'root','type':'row','children':[{'id':'hidden-stack','type':'stack','active':'nd-hidden','children':[{'id':'other','type':'block','content':{'tab':'active'}},{'id':'nd-hidden','type':'block','content':{'mod':'namedrop'}}]}]}
 hpath=ROOT/'app-home/layouts/hidden-proof.json';hpath.write_text(json.dumps(hidden))
 (ROOT/'app-home/layouts/.state').mkdir(exist_ok=True)
 (ROOT/'app-home/layouts/.state/hidden-proof.json').write_text(json.dumps({'nodes':{'hidden-stack':{'active':'other'}}}))
 app('layout.switch',{'name':'hidden-proof'});wait_layout('hidden-proof');time.sleep(.6)
 core_status=json.loads(cmd('server','status').stdout)
 doctor=nd('--json','--endpoint','hc:'+core_status['core']['id'],'--space',space['space'],'--pane',space['terminal'],'doctor',ok=False)
 report=json.loads(doctor.stdout)
 (OUT/'doctor-hidden.json').write_text(json.dumps(report,indent=2))
 def find_check(value):
  if isinstance(value,dict):
   if value.get('code')=='ND-HC-004':return value
   for item in value.values():
    found=find_check(item)
    if found:return found
  if isinstance(value,list):
   for item in value:
    found=find_check(item)
    if found:return found
 check=find_check(report);assert check,report
 assert check['diagnostic']['shown']==False,check
 assert "isn't shown" in check['summary'],check
 added=dock();assert added['changed'] and added['docked'];time.sleep(.6)
 assert json.loads(cmd('--app','do','namedrop.ping').stdout)['ok']
 visible_report=json.loads(nd('--json','--endpoint','hc:'+core_status['core']['id'],'--space',space['space'],'--pane',space['terminal'],'doctor',ok=False).stdout)
 visible_check=find_check(visible_report)
 assert visible_check['diagnostic']['shown'] and visible_check['diagnostic']['ping']['ok'],visible_check
 checks['hidden_stack']={'doctor':check,'dock':added,'doctor_after':visible_check}
 assert 'namedrop-owned-dock' in path.read_text() and 'namedrop-owned-dock' in hpath.read_text()
 edited=json.loads(hpath.read_text())
 edited['children'][0]['children'][1]['content']={'tab':'active'}
 hpath.write_text(json.dumps(edited))
 time.sleep(.6)
 removed=json.loads(nd('--json','hc','install','--remove','--input-json','{"confirmed":true}').stdout)['data']
 assert removed['removed'] and not (ROOT/'app-home/mods/namedrop').exists()
 assert path.read_bytes()==before
 assert 'namedrop-owned-dock' not in hpath.read_text()
 time.sleep(.6)
 assert status()['layout']=='hidden-proof',status()
 process.terminate();process.wait(timeout=10)
 process=subprocess.Popen([str(HCX),'--app'],env=env,stdout=log,stderr=log)
 for _ in range(150):
  restarted=cmd('--app','status',ok=False)
  if restarted.returncode==0:break
  time.sleep(.2)
 else:raise AssertionError('app failed to restart after removal')
 assert json.loads(restarted.stdout)['layout']=='hidden-proof',restarted.stdout
 refused=nd('--json','hc','dock',ok=False);assert refused.returncode!=0
 assert 'Install Namedrop' in json.loads(refused.stdout)['error']['message']
 checks['uninstall']={'removed':removed,'all_owned_removed':True,'inactive_layout_exact_restore':True,'layout_retained_after_restart':True,'missing_mod_refused':True}
finally:
 if process is not None:
  process.terminate()
  try:process.wait(timeout=10)
  except subprocess.TimeoutExpired:process.kill();process.wait(timeout=5)
 if core:cmd('server','stop',ok=False)
 checks['cleanup']={'app_exited':process is None or process.poll() is not None,'core_socket_absent':not (ROOT/'run/herdr-core'/str(env['ND_HC_SESSION']+'.sock')).exists(),'claude_launcher':str(Path.home().joinpath('.local/bin/claude').readlink())}
 (OUT/'checks.json').write_text(json.dumps(checks,indent=2))
print(json.dumps(checks,indent=2))
