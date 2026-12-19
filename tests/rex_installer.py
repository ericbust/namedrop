"""Installer filesystem integration against a scripted local control server.

Use rex_install_live.py for the actual Lua parser and scratch Rex builds.
"""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

spec=importlib.util.spec_from_file_location('scripted_rex',Path(__file__).resolve().parent/'support/scripted_rex.py')
scripted_rex=importlib.util.module_from_spec(spec);spec.loader.exec_module(scripted_rex)
BINARY=Path(sys.argv[1]).resolve()
LINE='pcall(require, "namedrop");'
MANAGED='-- Managed by Namedrop. `namedrop install` rewrites this file, so edits here are lost.'

with tempfile.TemporaryDirectory(prefix='nd-u7-protocol-',dir='/tmp') as folder:
    root=Path(folder)
    def case(name,contents=b'-- personal config\n',custom=False):
        place=root/name;place.mkdir();(place/'home').mkdir();(place/'state/runtime').mkdir(parents=True);(place/'state/runtime/owner').write_text('standalone\n')
        config=place/('custom/init.lua' if custom else 'home/.config/rex/init.lua');config.parent.mkdir(parents=True,exist_ok=True)
        if contents is not None:config.write_bytes(contents)
        return place,config,scripted_rex.InstallServer(place,config)
    def run(place,server,*args,ok=True):
        env={'HOME':str(place/'home'),'PATH':'/usr/bin:/bin','NAMEDROP_STATE_DIR':str(place/'state'),'REX_SERVER':'unix://'+str(server.socket),'SHELL':'/bin/none'}
        p=subprocess.run([str(BINARY),'--json','install',*args,'--input-json','{"confirmed":true}'],env=env,input=b'',capture_output=True,timeout=30)
        if ok:assert p.returncode==0,(args,p.returncode,p.stdout,p.stderr)
        else:assert p.returncode!=0,(args,p.stdout,p.stderr)
        return p
    def files(place):return {str(p.relative_to(place)):p.read_bytes() for p in place.rglob('*') if p.is_file()}
    for name,contents in [('absent',None),('return',b'return {}\n'),('comment',b'-- no newline'),('paren',b'(function() return 1 end)()\n'),('crlf',b'-- config\r\n'),('comment-require',b'-- require("namedrop")\n'),('string-require',b'local s = \'require("namedrop")\'\n')]:
        place,config,server=case(name,contents,custom=name=='return')
        try:
            run(place,server);after=files(place);run(place,server);assert files(place)==after,'second install changed a file'
            record=json.loads((place/'home/.config/namedrop/rex.json').read_text());assert record['line']=='inserted' and record['config']==str(config) and record['module']==str(config.parent/'namedrop.lua')
            run(place,server,'--remove');assert config.read_bytes()==(contents or b'');assert not (config.parent/'namedrop.lua').exists();assert not (place/'home/.config/namedrop/rex.json').exists()
            assert not (place/'home/.agents/skills/namedrop').exists();assert (place/'state/runtime/retired.json').exists()
        finally:server.close()
    place,config,server=case('ownership')
    try:
        (config.parent/'namedrop.lua').write_text('-- my module\n');p=run(place,server,ok=False);assert b'not managed' in p.stdout;assert config.read_bytes()==b'-- personal config\n'
    finally:server.close()
    place,config,server=case('printed')
    try:
        original=config.read_bytes();run(place,server,'--print-config');assert config.read_bytes()==original
        path=place/'home/.config/namedrop/rex.json';r=json.loads(path.read_text());assert r['line']=='printed'
        config.write_text(LINE+'\n'+original.decode());run(place,server);assert json.loads(path.read_text())['line']=='present'
        run(place,server,'--remove');assert config.read_text().startswith(LINE),'personal line was removed'
    finally:server.close()
    # The person's own line, deleted later, is inserted by the next install,
    # because the person asked to install; only an inserted line stays out.
    place,config,server=case('present-deleted',(LINE+'\n-- personal config\n').encode())
    try:
        path=place/'home/.config/namedrop/rex.json';run(place,server);assert json.loads(path.read_text())['line']=='present'
        config.write_text('-- personal config\n');run(place,server)
        assert config.read_text()==LINE+'\n-- personal config\n' and json.loads(path.read_text())['line']=='inserted'
    finally:server.close()
    place,config,server=case('removed-line')
    try:
        run(place,server);config.write_text('-- person removed it\n');run(place,server);assert config.read_text()=='-- person removed it\n';assert json.loads((place/'home/.config/namedrop/rex.json').read_text())['line']=='removed'
        run(place,server);assert config.read_text()=='-- person removed it\n'
    finally:server.close()
    place,config,server=case('symlink')
    try:
        target=place/'real.lua';config.rename(target);config.symlink_to(target);run(place,server);assert config.is_symlink() and target.read_text()=='-- personal config\n';assert (config.parent/'namedrop.lua').is_file()
        config.unlink();config.write_text('-- now regular\n');run(place,server);assert config.read_text().startswith(LINE)
    finally:server.close()
    for scenario in ['before','after','warning','person-change']:
        place,config,server=case(scenario)
        try:
            before=config.read_bytes();server.fail_before=scenario=='before';server.fail_at=2 if scenario in ['after','person-change'] else None;server.warning=scenario=='warning';server.edit_during_error=scenario=='person-change'
            p=run(place,server,ok=scenario=='warning')
            if scenario in ['before','after']:assert config.read_bytes()==before
            if scenario=='person-change':assert config.read_text()=='-- edited by person\n' and list(config.parent.glob('*.bak'))
        finally:server.close()
    for edited in [False, True]:
        place,config,server=case('reload-wording-'+str(edited))
        try:
            server.fail_at=2
            p=run(place,server,*([] if edited else ['--print-config']),ok=False)
            diagnostic='{"diagnostics":[{"message":"fixture diagnostic","severity":"error"}],"generation":2}'
            expected=('Rex rejected the edit: ' if edited else 'Rex rejected its configuration: ')+diagnostic
            if edited:expected+=f'. Restored {config} byte for byte.'
            assert json.loads(p.stdout)['error']['message']==expected,p.stdout
        finally:server.close()
    for field,edited in [(field,edited) for field in ['module','launcher','state'] for edited in [False,True]]:
        original=b'-- personal config\n' if edited else (LINE+'\n-- personal config\n').encode()
        place,config,server=case('wrong-'+field+str(edited),original)
        try:
            server.wrong=field;p=run(place,server,ok=False)
            report={'confirmed':False,'module':str(config.parent/'namedrop.lua'),'launcher':str(BINARY),'state':str(place/'state'),'line':'inserted' if edited else 'present',
                    'config':{'path':str(config),'exists':True},'actions_complete':True,'diagnostics':[],'error':None,
                    'env':dict.fromkeys(['HOME','XDG_CONFIG_HOME','XDG_STATE_HOME','XDG_RUNTIME_DIR','REX_SERVER']),
                    'keys':[{'key':'alt+shift+cmd+'+key,'action':'namedrop_'+action,'status':'not_bound','source':None,'effective_action':None}
                            for key,action in [('i','name'),('m','manage'),('h','doctor'),('s','status'),('o','tour')]]}
            report['about']={k:report[k] for k in ['module','launcher','state']};report['about']['module']='@'+report['module'];report['about'][field]='/another/install'
            expected="Namedrop's module is not confirmed: "+json.dumps(report,sort_keys=True,separators=(',',':'))
            if edited:expected+=f'. Restored {config} byte for byte.'
            assert json.loads(p.stdout)['error']['message']==expected,p.stdout
            assert config.read_bytes()==original
            assert not (place/'home/.config/namedrop/rex.json').exists()
            assert not (config.parent/'namedrop.lua').exists()
            assert not (place/'home/.agents/skills/namedrop').exists()
            assert not (place/'home/.local/bin/namedrop').exists()
            server.wrong=None
            run(place,server)
            assert (place/'home/.config/namedrop/rex.json').exists()
        finally:server.close()
    for shape in ['file-outside','directory-outside','dangling','dangling-directory','link-directory','directory']:
        place,config,server=case('permissions-'+shape)
        try:
            claude=place/'home/.claude';claude.mkdir()
            settings=claude/'settings.json';outside=place/'outside';outside.mkdir()
            outside_settings=outside/'settings.json';outside_settings.write_text('{}\n')
            if shape=='file-outside':settings.symlink_to(outside_settings)
            elif shape=='directory-outside':
                account=place/'home/account';account.symlink_to(outside)
                settings=account/'settings.json'
            elif shape=='dangling-directory':
                account=place/'home/account';account.symlink_to(place/'home/missing-account')
                settings=account/'settings.json'
            elif shape=='dangling':settings.symlink_to(claude/'missing.json')
            elif shape=='link-directory':settings.symlink_to(claude/'a-directory');(claude/'a-directory').mkdir()
            else:settings.mkdir()
            env={'HOME':str(place/'home'),'PATH':'/usr/bin:/bin','NAMEDROP_STATE_DIR':str(place/'state'),
                 'REX_SERVER':'unix://'+str(server.socket),'SHELL':'/bin/none','CLAUDE_CONFIG_DIR':str(settings.parent)}
            before_link=os.readlink(settings) if settings.is_symlink() else None
            p=subprocess.run([str(BINARY),'--json','install','--input-json','{"confirmed":true}'],env=env,input=b'',capture_output=True,timeout=30)
            assert p.returncode==0,(shape,p.stdout,p.stderr)
            assert b'Namedrop skipped Claude Code permissions:' in p.stderr,(shape,p.stderr)
            assert (place/'home/.config/namedrop/rex.json').is_file()
            assert outside_settings.read_text()=='{}\n'
            if before_link is not None:assert settings.is_symlink() and os.readlink(settings)==before_link
            if shape=='directory-outside':assert account.is_symlink() and os.readlink(account)==str(outside)
            if shape=='dangling-directory':
                assert account.is_symlink() and os.readlink(account)==str(place/'home/missing-account')
                assert not (place/'home/missing-account').exists()
            if shape=='dangling':assert not (claude/'missing.json').exists()
            if shape in ['directory','link-directory']:assert list(settings.iterdir())==[]
        finally:server.close()
    def backups(config):return sorted(config.parent.glob(config.name+'.namedrop-*.bak'))
    # The lease refuses before the baseline: a standalone runtime under a
    # Herdr install record reports ND-INSTALL-002 and reloads nothing.
    place,config,server=case('refused')
    try:
        release=place/'state/runtime/releases'/hashlib.sha256(BINARY.read_bytes()).hexdigest();release.mkdir(parents=True)
        (release/'namedrop').write_bytes(BINARY.read_bytes());(release/'namedrop').chmod(0o700)
        (release/'runtime.json').write_bytes((Path(__file__).resolve().parents[1]/'runtime.json').read_bytes())
        (place/'state/runtime/current').symlink_to('releases/'+release.name)
        launcher=place/'state/runtime/namedrop';launcher.write_text('#!/bin/sh\nexec "$(dirname "$0")/current/namedrop" "$@"\n');launcher.chmod(0o700)
        herdr=place/'herdr/runtime';(herdr/'current').mkdir(parents=True);(herdr/'owner').write_text('herdr\n')
        (herdr/'namedrop').write_text('#!/bin/sh\nexit 0\n');(herdr/'namedrop').chmod(0o700)
        (place/'home/.config/namedrop').mkdir(parents=True);(place/'home/.config/namedrop/state-directory').write_text(str(herdr.parent)+'\n')
        env={'HOME':str(place/'home'),'PATH':'/usr/bin:/bin','NAMEDROP_STATE_DIR':str(place/'state'),'REX_SERVER':'unix://'+str(server.socket),'SHELL':'/bin/none'}
        p=subprocess.run([str(launcher),'--json','install','--input-json','{"confirmed":true}'],env=env,input=b'',capture_output=True,timeout=30)
        assert p.returncode!=0 and b'ND-INSTALL-002' in p.stdout,(p.returncode,p.stdout,p.stderr)
        assert server.reloads==0,'a refused install reloaded the config'
        assert config.read_bytes()==b'-- personal config\n' and not (config.parent/'namedrop.lua').exists()
    finally:server.close()
    # Bytes that are not UTF-8 are edited as bytes, and removal returns them.
    # Only the newest backup is kept once each edit stands.
    place,config,server=case('latin1',b'-- caf\xe9 config\nlocal x = 1\n')
    try:
        before=config.read_bytes();run(place,server);assert config.read_bytes()==LINE.encode()+b'\n'+before
        assert [b.read_bytes() for b in backups(config)]==[before];inserted=config.read_bytes()
        assert json.loads((place/'home/.config/namedrop/rex.json').read_text())['line']=='inserted'
        run(place,server,'--remove');assert config.read_bytes()==before
        assert [b.read_bytes() for b in backups(config)]==[inserted],'older backups were kept'
    finally:server.close()
    # An edit that fails changes nothing and installs as --print-config does,
    # with the line, the reason, and where it goes.
    if os.geteuid()!=0:
        place,config,server=case('unwritable')
        try:
            before=config.read_bytes();run(place,server,'--print-config');config.parent.chmod(0o555)
            try:p=run(place,server)
            finally:config.parent.chmod(0o755)
            data=json.loads(p.stdout)['data'];assert config.read_bytes()==before and not backups(config),data
            assert data['line']=='printed' and data['manual_config'] and 'could not edit' in data['reason'] and str(config) in data['instruction'] and data['config_line']==LINE,data
            assert json.loads((place/'home/.config/namedrop/rex.json').read_text())['line']=='printed'
            run(place,server);assert config.read_bytes()==LINE.encode()+b'\n'+before
        finally:server.close()
    # Removal finishes over a file that was already broken, and over a reload
    # that fails with no edit; an error its own edit makes still restores.
    for name in ['remove-broken','remove-unedited','remove-rollback']:
        place,config,server=case(name)
        try:
            run(place,server,*(['--print-config'] if name=='remove-unedited' else []));edited=config.read_bytes()
            if name=='remove-rollback':server.fail_at=server.reloads+2
            else:server.fail_before=True
            p=run(place,server,'--remove',ok=name!='remove-rollback')
            if name=='remove-rollback':
                assert config.read_bytes()==edited and b'Restored' in p.stdout and (place/'home/.config/namedrop/rex.json').exists(),p
                continue
            data=json.loads(p.stdout)['data'];assert data['removed'] is True,data
            assert ('config_error' in data)==(name=='remove-broken'),data
            assert config.read_bytes()==b'-- personal config\n' and not (config.parent/'namedrop.lua').exists() and not (place/'home/.config/namedrop/rex.json').exists()
        finally:server.close()
    def tree(place):
        return {str(p.relative_to(place)):(os.readlink(p) if p.is_symlink() else p.read_bytes() if p.is_file() else None)
                for p in place.rglob('*') if p.name!='r.sock'}
    # install.sh lists the preview's targets before it asks, and the report's
    # after. Every file the install writes must be under one of them.
    for shell,login in [('/bin/zsh',None),('/bin/zsh','linked'),('/bin/bash','.bash_profile'),('/bin/bash',None),('/bin/sh',None)]:
        place,config,server=case('targets'+shell.replace('/','-')+str(login))
        try:
            extra={'SHELL':shell,'CLAUDE_CONFIG_DIR':str(place/'claude config'),'CODEX_HOME':str(place/'codex home')}
            if login=='linked':
                # A snapshot of .zshrc through this link would fail with ENOTDIR.
                directory=place/'home/zsh'
                directory.symlink_to(config)
                extra['ZDOTDIR']=str(directory)
            elif login:(place/'home'/login).write_text('# mine\n')
            env={'HOME':str(place/'home'),'PATH':'/usr/bin:/bin','NAMEDROP_STATE_DIR':str(place/'state'),'REX_SERVER':'unix://'+str(server.socket),**extra}
            before=tree(place)
            p=subprocess.run([str(BINARY),'--install-preview'],env=env,input=b'',capture_output=True,timeout=30)
            assert p.returncode==0,(shell,p)
            assert tree(place)==before,'the preview wrote a file'
            preview=json.loads(p.stdout);listed=[(t['what'],t['path']) for t in preview['targets']]
            assert preview['config']==str(config) and preview['module']==str(config.parent/'namedrop.lua'),preview
            p=subprocess.run([str(BINARY),'--json','install','--input-json','{"confirmed":true}'],env=env,input=b'',capture_output=True,timeout=30)
            assert p.returncode==0,(shell,p)
            report=json.loads(p.stdout)['data']
            assert [(t['what'],t['path']) for t in report['targets']]==listed,'the report names other targets'
            after=tree(place);paths=[Path(path) for _,path in listed]+[place/'state']
            for name in sorted(k for k in after.keys()|before.keys() if before.get(k)!=after.get(k)):
                path=place/name
                backup=path.parent==config.parent and path.name.startswith(config.name+'.namedrop-')
                assert backup or any(path==t or t in path.parents for t in paths),(shell,name,'written but not listed')
            for what,path in listed:assert Path(path).exists(),(shell,what,path,'listed but not written')
            startup={path for what,path in listed if what=='PATH lines'}
            home=place/'home'
            expected={'/bin/zsh':{home/'.zshrc'},'/bin/bash':{home/'.bashrc',home/(login or '.profile')},'/bin/sh':set()}[shell]
            if login=='linked':
                expected=set()
                assert report['shell_command']['path_configured'] is False
            assert startup=={str(p) for p in expected},(shell,startup)
            assert {str(p) for p in report['shell_command']['shell_startup_files']}==startup
            assert ('Claude Code package',str(home/'.claude/skills/namedrop')) in listed
            assert ('Codex package',str(home/'.agents/skills/namedrop')) in listed
            assert ('Claude Code permissions',str(place/'claude config/settings.json')) in listed
        finally:server.close()
    # Without a server the preview stops in plain words and writes nothing.
    place,config,server=case('no-server');server.close()
    env={'HOME':str(place/'home'),'PATH':'/usr/bin:/bin','REX_SERVER':'unix://'+str(place/'gone.sock'),'SHELL':'/bin/zsh'}
    before=tree(place)
    p=subprocess.run([str(BINARY),'--install-preview'],env=env,input=b'',capture_output=True,timeout=30)
    assert p.returncode==69 and not p.stdout,p
    message=p.stderr.decode()
    assert 'Start Rex' in message and 'sh scripts/install.sh again' in message and '{' not in message,message
    assert tree(place)==before
print('protocol installer guards, rollback, identity, idempotence, removal and targets passed')
