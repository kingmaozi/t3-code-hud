"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const REPO = path.resolve(__dirname, "..");
const UI_PATH = path.join(REPO, "plugins/t3-hub-companion/ui.js");
const MANIFEST_PATH = path.join(REPO, "plugins/t3-hub-companion/plugin.json");
const uiSource = fs.readFileSync(UI_PATH, "utf8");

const sleep = (ms = 10) => new Promise((r) => setTimeout(r, ms));
const dom = require("../hud-ui/src/companion/contract-dom.ts");
const { makeDoc, makeFakeEditor } = dom;
const { ROUTE, SETTINGS, MODELS, CLAIM_EVIL, BRIEF, ADVICE, BRIEF_MARKDOWN, defaultRpc, makeHarness, scopedCallsAfter, fakeRemotePayload } = require("../hud-ui/src/companion/contract-fixtures.ts");
const createHarness = opts => makeHarness(dom, sandbox => vm.runInNewContext(uiSource, Object.assign(sandbox, {crypto: require("node:crypto").webcrypto, TextEncoder}), {filename:"ui.js"}), opts);

async function mountPlugin(h) {
  assert.equal(typeof h.pendingFactory, "function", "plugin should self-register into __t3HubPendingPlugins");
  const instance = h.pendingFactory(h.ctx); await sleep(20); return instance;
}

const deferred = () => Promise.withResolvers();

function strategyFixture(brief = BRIEF, revision = 2) {
  let items = brief.confirmedRules.map(({id,text,polarity}) => ({id,text,kind:polarity==="forbid"?"redline":"goal",source:"legacy_confirmed"}));
  return (action,p) => {
    if (action.endsWith("strategy:apply")) {
      if (p.baseRevision !== revision) return {ok:false,code:"REVISION_CONFLICT"};
      if (p.op === "packHandoff") {
        const ids = Array.isArray(p.ids) ? p.ids : [];
        if (!ids.length) return {ok:false,code:"INVALID_PARAMS"};
        const selected = ids.map(id => items.find(item => item.id === id)?.text).filter(Boolean);
        if (selected.length !== ids.length) return {ok:false,code:"INVALID_PARAMS"};
        return {ok:true,revision,handoffPackage:selected.join("\n")};
      }
      if (p.op === "add") items = [...items,{...p.item,id:"manual-"+(revision+1),source:"manual"}];
      if (p.op === "remove") items = items.filter(item=>item.id!==p.id);
      revision++;
    }
    return {ok:true,revision,mode:p.mode??"stable",items,preferences:{},ephemeral:false};
  };
}

function switchContext(h, context, projectRoot) {
  h.ctx.state.context = context;
  h.ctx.state.projectRoot = projectRoot ?? null;
  h.ctx.state.threadId = context?.threadId ?? null; h.ctx.currentThreadId = () => context?.threadId || "";
  for (const fn of h.eventHandlers.route || []) fn({});
}

const {equal:eq, deepEqual:deep, ok} = assert;
async function mounted(rpcHandler) {
  const h = createHarness({rpcHandler}); h.instance = await mountPlugin(h); return h;
}
const local = (h,threadId) => switchContext(h,{threadId, environmentId:"local",projectRoot:"/tmp/"+threadId},"/tmp/"+threadId);
const input = (h,field,value) => h.actions.input({target:{name:"companion"+field,value}});
const bubble = h => h.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-bubble-host");
function primary(h) {
  const target = bubble(h).querySelector('[data-bubble-action="primary"]');
  ok(target); bubble(h).dispatch("click",{target});
}
function includes(html,...parts) { for (const part of parts) ok(html.includes(part), "expected "+part); }
function excludes(html,...parts) { for (const part of parts) ok(!html.includes(part), "unexpected "+part); }
const plain = value => JSON.parse(JSON.stringify(value));
const report = "thread:reportRemoteProjection";
const remote = {remote:true,environmentId:"env-9",projectId:"p1",worktreeId:"w1",threadId:"t1"};
const scopeKeys = ["environmentId","projectId","threadId","worktreeId"];
const hint = "等待远端会话身份同步";
test("plugin.json manifest and ui.js bundle contract", () => {
  const manifest = JSON.parse(fs.readFileSync(MANIFEST_PATH,"utf8"));
  eq(manifest.id,"t3-hub-companion"); eq(manifest.official,true); eq(manifest.ui,"./ui.js");
  deep(manifest.slots,["title-bar","drawer","settings-tab"]); eq(Object.hasOwn(manifest,"backend"),false);
  const bytes=fs.statSync(UI_PATH).size;
  ok(bytes>10000 && bytes<4*1024*1024); assert.doesNotMatch(uiSource,/\beval\s*\(|new\s+Function\s*\(/);
});
test("plugin mounts title button, drawer and settings; dynamic text is escaped", async () => {
  const h=await mounted(); ok(h.instance);
  eq(h.ctx.titleSlot.querySelector("button").textContent,"小助手");
  eq(h.drawerApps.companion.label(),"小助手"); eq(h.settingsTabs.companion.label(),"伴随小助手");
  ok(h.styles.some(c=>c.includes(".t3-comp-"))); eq(rpcCalls(h,"probe").length,0);
  const drawer=pane(h).innerHTML, settings=pane(h,true).innerHTML;
  includes(drawer,"随身账本","红线禁令"); excludes(drawer,"<img src=x onerror");
  includes(settings,"脱敏防火墙",'data-action="companion-probe"');
  for(const html of [drawer,settings]) { includes(html,"&lt;script&gt;"); excludes(html,"<script>alert(1)</script>"); }
});
test("tiptap safe-fill: 5 guards + single paste transaction, never Enter", async () => {
  const h=await mounted(), hooks=h.hooks, document=h.document; ok(hooks);
  const {editorEl,calls,shell}=h.mountComposer();
  eq(hooks.safeFillComposer("请补齐并自测",{document,editorElement:editorEl}).filled,true);
  eq(calls.dispatch.length,1); eq(calls.dispatch[0].text,"请补齐并自测"); eq(calls.focus,1);
  eq(calls.dispatch[0].metas.composerClipboardEdit,"paste"); eq(calls.dispatch[0].metas.closeHistory,true); shell.remove();
  for(const [editorOpts,options,reason] of [
    [{text:"已有内容"},{},"non_empty_doc"],[{atom:true},{},"composer_atom"],[{composing:true},{},"composing"],
    [{},{answeringQuestion:true},"answering_question"],[{},{hasAttachments:true},"has_attachments"],[{},{hasQueuedTurn:true},"has_queued_turn"],
  ]) {
    const m=h.mountComposer({editorOpts}), res=hooks.safeFillComposer("新草稿",{document,editorElement:m.editorEl,...options});
    eq(res.filled,false); eq(res.reason,reason); eq(m.calls.dispatch.length,0); m.shell.remove();
  }
  const m=h.mountComposer(); m.shell.appendChild(document.createElement("div")).setAttribute("data-attachment","1");
  eq(hooks.safeFillComposer("新草稿",{document,editorElement:m.editorEl}).reason,"has_attachments"); eq(m.calls.dispatch.length,0); m.shell.remove();
  const plainEl=document.body.appendChild(document.createElement("div")), result=hooks.safeFillComposer("新草稿",{document,editorElement:plainEl});
  eq(result.filled,false); eq(result.reason,"editor_unavailable");
  const guards={docEmpty:true,hasComposerAtom:false,composing:false,answeringQuestion:false,hasAttachments:false,hasQueuedTurn:false};
  eq(hooks.evaluateFillGuards(guards).ok,true); eq(hooks.evaluateFillGuards({...guards,hasQueuedTurn:true}).reason,"has_queued_turn");
  eq(hooks.inspectDocEmpty(makeDoc("hi",false)).docEmpty,false); eq(hooks.inspectDocEmpty(makeDoc("",false)).docEmpty,true);
  eq(hooks.inspectDocEmpty(makeDoc("",true)).hasComposerAtom,true);
});
test("dual skins: muse 4-state asset mapping and claude pixel SVG", async () => {
  const {hooks}=await mounted();
  for(const [name,states] of Object.entries({ask:["complete"],ok:["idle","rewrite"],checking:["checking","running","verifying"],
    warn:["missing_items","waiting_user","blocked","insufficient_evidence"]})) {
    const b64=fs.readFileSync(path.join(REPO,"plugins/t3-hub-companion/assets/muse-"+name+".png")).toString("base64").slice(0,60);
    for(const state of states) includes(hooks.selectMuseAsset(state),b64);
  }
  for(const state of ["complete","missing_items"]) eq(hooks.resolveMascotVisualStateForVerdict(state),state);
  const svg=hooks.renderClaudePixelSvg("complete",true);
  includes(svg,"#d97757","#e6896b","#b85a3d",'stroke="#18181b"'); eq(svg.match(/t3-comp-claude-foot/g)?.length,4);
  assert.doesNotMatch(svg,/https?:\/\//);
  const vb=svg.match(/viewBox="(\d+)\s+(\d+)\s+(\d+)\s+(\d+)"/); ok(vb && Number(vb[3])>Number(vb[4]),"claude svg must be wide (w > h)");
  excludes(svg,"#8a3f27");
  for(const [state,text] of [["missing_items","#b45309"],["waiting_user","#7c3aed"],["running","t3-comp-think-dot"],["verifying","t3-comp-think-dot"]])
    includes(hooks.renderClaudePixelSvg(state,true),text);
  for(const [state,text] of [["missing_items",">!</text>"],["waiting_user",">?"],["checking","t3-comp-think-dot"]])
    includes(hooks.renderClaudePixelSvg(state,true),text);
});
function mountSide(h) {
  const m=h.mountComposer(), wrap=h.document.body.appendChild(h.document.createElement("div"));
  wrap.setAttribute("data-side-chat-pane","true"); wrap.appendChild(m.shell); m.shell.isConnected=true;
  return {...m,wrap};
}
test("mascot anchoring excludes side-chat and modal occlusion", async () => {
  const h=await mounted(), {hooks,document}=h, side=mountSide(h);
  eq(hooks.findMainComposerShell(document,"/chat/x"),null); side.wrap.remove();
  const {shell}=h.mountComposer();
  eq(hooks.findMainComposerShell(document,"/chat/x"),shell); eq(hooks.findMainComposerShell(document,"/settings"),null);
  eq(hooks.isComposerOccludedByModal(document),false);
  const dialog=document.body.appendChild(document.createElement("div")); dialog.setAttribute("role","dialog");
  dialog._rect={width:400,height:300,top:10,right:500,bottom:310,left:100,x:100,y:10};
  eq(hooks.isComposerOccludedByModal(document),true);
});
test("visual regression: mascot z-index below drawer; drawer/settings occlusion hides mascot", async () => {
  const h=await mounted(), css=h.styles.join("\n");
  const hostRule=css.match(/\.t3-comp-mascot-host\{([^}]*)\}/)?.[1] ?? "";
  const zMatch=hostRule.match(/z-index:\s*(\d+)/);
  ok(zMatch,"mascot host z-index missing"); ok(Number(zMatch[1])<9993,"mascot z-index "+zMatch[1]+" must be < 9993 (drawer root)");
  const rowRule=css.match(/\.t3-comp-row\{([^}]*)\}/)?.[1] ?? "";
  includes(rowRule,"min-width:0");
  const inputRule=css.match(/(?:^|\n)\.t3-comp-input\{([^}]*)\}/)?.[1] ?? "";
  excludes(inputRule,"flex:1 1 180px"); includes(inputRule,"min-width:0"); excludes(inputRule,"min-width:180px");
  const rowInputRule=css.match(/\.t3-comp-row > \.t3-comp-input\{([^}]*)\}/)?.[1] ?? "";
  includes(rowInputRule,"flex:1 1 180px"); includes(rowInputRule,"min-width:0");
  const {hooks,document}=h; h.mountComposer();
  const host=()=>document.getElementById("t3-comp-mascot-host");
  const fireVisible=async()=>{ for(const fn of h.eventHandlers.visible||[]) fn({}); await sleep(30); };
  eq(hooks.isComposerOccludedByModal(document),false);
  await fireVisible(); ok(host()); eq(host().hidden,false);
  const drawer=document.body.appendChild(document.createElement("div"));
  drawer.id="t3-sidecar-hub-root"; drawer.classList.add("is-open");
  eq(hooks.isComposerOccludedByModal(document),true);
  await fireVisible(); eq(host().hidden,true);
  drawer.classList.remove("is-open");
  eq(hooks.isComposerOccludedByModal(document),false);
  await fireVisible(); eq(host().hidden,false);
  const panel=document.body.appendChild(document.createElement("div"));
  panel.id="t3-hub-settings-panel"; panel.hidden=false;
  eq(hooks.isComposerOccludedByModal(document),true);
  await fireVisible(); eq(host().hidden,true);
  panel.hidden=true;
  eq(hooks.isComposerOccludedByModal(document),false);
  await fireVisible(); eq(host().hidden,false);
  drawer.remove(); panel.remove();
});
test("analyze shows escaped bubble; fill degrades to copy when composer non-empty", async () => {
  const h=createHarness(), composer=h.mountComposer(); await mountPlugin(h); click(h,"analyze"); await sleep();
  const request=rpcCalls(h,"analyze")[0]; eq(request.threadId,"t1"); ok(!Object.hasOwn(request,"fallbackCwd"));
  includes(bubble(h).innerHTML,"&lt;img","填入主框"); excludes(bubble(h).innerHTML,"<img src=x onerror");
  primary(h); await sleep(); eq(composer.calls.dispatch.length,1); eq(composer.calls.dispatch[0].metas.composerClipboardEdit,"paste");
  ok(h.toasts.some(t=>t.includes("未自动发送")));
  const fake=makeFakeEditor({text:"用户正在写的东西"}); composer.editorEl.editor=fake.editor; h.copied.length=0;
  click(h,"fill-draft"); await sleep(); eq(fake.calls.dispatch.length,0); ok(h.copied.some(t=>t.includes("请补齐并自测")));
  includes(bubble(h).innerHTML,"输入框里已经有字了");
});
test("remote scope: exactly four IDs, never projectRoot/fallbackCwd (not even null)", async () => {
  const h=await mounted(), hooks=h.hooks, projectRoot="/should/not/leak";
  const built=hooks.buildCompanionScope({...remote,threadId:"t9",projectRoot});
  eq(built.ok,true); deep(Object.keys(built.scope).sort(),scopeKeys); ok(!Object.hasOwn(plain(built.scope),"fallbackCwd"));
  eq(hooks.buildCompanionScope({...remote,worktreeId:undefined}).ok,false);
  eq(typeof hooks.readRemoteProjection,"function"); hooks.readRemoteProjection=()=>fakeRemotePayload();
  const mark=h.calls.length; switchContext(h,{...remote,projectRoot},projectRoot); await sleep();
  eq(scopedCallsAfter(h,mark)[0].action,"companion:"+report);
  for(const {action,payload} of h.calls.slice(mark)) if(action!=="companion:cancel") {
    ok(!Object.hasOwn(payload,"projectRoot") && !Object.hasOwn(payload,"fallbackCwd")); eq(payload.projectRoot,undefined);
    if(action==="companion:thread:state") deep(Object.keys(payload).sort(),scopeKeys);
  }
  const rp=rpcCalls(h,report)[0]; deep(Object.keys(rp).sort(),[...scopeKeys,"projection"].sort());
  eq(rp.projection.threadId,"t1"); eq(rp.projection.sequence,7); eq(rp.projection.full,true);
  excludes(JSON.stringify(rp.projection),"safe-token-fixture");
  deep(plain(rp.projection.messages[0].attachments),[{name:"a.png",mimeType:"image/png"}]);
});
test("dispose removes mascot host and title button", async () => {
  const h=createHarness(); h.mountComposer(); const instance=await mountPlugin(h);
  const host=()=>h.document.getElementById("t3-comp-mascot-host"), btn=h.ctx.titleSlot.querySelector("button");
  ok(host()); ok(btn); instance.dispose(); eq(host(),null); ok(!h.ctx.titleSlot.children.includes(btn));
});
test("P1-01: isRemote / cleared-context / route-env mismatch never build a local scope", async () => {
  const h=await mounted(), el=pane(h);
  for(const context of [{isRemote:true,environmentId:"env-9",threadId:"t1",projectRoot:"/leak/proj"},null,{environmentId:"local",threadId:"t1",projectRoot:"/tmp/proj"}]) {
    const mark=h.calls.length;
    switchContext(h,context,context?"/tmp/proj":null); await sleep(); eq(scopedCallsAfter(h,mark).length,0);
    excludes(JSON.stringify(h.calls.slice(mark)),"/leak/proj");
    excludes(JSON.stringify(h.calls.slice(mark).filter(c=>c.action!=="companion:cancel")),"/tmp/proj");
    includes(el.innerHTML,hint); h.ctx.routeKey=()=>"/_t3_env_/env-9/t1";
  }
});
test("P1-02: remote projection payload builder strips binaries and validates thread", async () => {
  const {hooks}=await mounted(), msg=fakeRemotePayload().messages[0]; msg.attachments[0].url="http://evil/x";
  const raw={thread:{id:"t1"},sequence:42,running:true,messages:[msg],turnItems:[{id:"m2",kind:"assistant_message",text:"回复内容",createdAt:1700000001000}]};
  const p=hooks.buildRemoteProjectionPayload(raw,"t1");
  eq(p.threadId,"t1"); eq(p.sequence,42); eq(p.full,true); eq(p.running,true);
  deep(plain(p.messages.find(m=>m.messageId==="m1").attachments),[{name:"a.png",mimeType:"image/png"}]);
  excludes(JSON.stringify(p),"safe-token-fixture","evil"); eq(p.messages.find(m=>m.messageId==="m2").role,"assistant");
  eq(hooks.buildRemoteProjectionPayload(raw,"other-thread"),null);
});
test("P1-02: remote without a fiber projection hints instead of blind-calling analyze/state", async () => {
  const h=await mounted(), el=pane(h), mark=h.calls.length;
  switchContext(h,remote); await sleep(); includes(el.innerHTML,hint);
  click(h,"analyze"); await sleep(); eq(scopedCallsAfter(h,mark).length,0);
});
test("P1-03: confirm button only for human+anchored; status labels and prohibition pinning", async () => {
  const claims=[["prohibition","forbid","human","anchored","红线约定A"],["goal","require","human","confirmed","已确认约定"],
    ["done_when","require","agent_callback","anchored","代理提议约定"],["gap","allow","system","inferred","系统推断项"],
    ["correction","forbid","human","revoked","已撤销禁令"]].map(([kind,polarity,actor,status,text],i)=>({...CLAIM_EVIL,id:"c"+(i+1),kind,polarity,actor,status,text}));
  const h=await mounted((a,p)=>a.endsWith("ledger:list")?{ok:true,revision:5,claims}:defaultRpc(a,p)), html=pane(h).innerHTML;
  includes(html,"待确认","已确认","推断","已撤销",'companion-ledger-confirm" data-id="c1"'); eq(html.match(/companion-ledger-confirm/g)?.length,1);
  for(const text of ["红线约定A","已撤销禁令"]) ok(html.indexOf(text)>=0 && html.indexOf(text)<html.indexOf("已确认约定"));
});
test("P1-04: stale thread data discarded; cancel targets the scope just left", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{
    if(!a.endsWith("ledger:list")) return defaultRpc(a,p);
    if(p.threadId==="t1") await gate.promise;
    return {revision:p.threadId==="t1"?3:9,claims:[{...CLAIM_EVIL,text:p.threadId==="t1"?"A会话秘密约定":"B会话约定"}]};
  });
  const el=pane(h); local(h,"t2"); await sleep(); gate.resolve(); await sleep();
  includes(el.innerHTML,"B会话约定"); excludes(el.innerHTML,"A会话秘密约定");
  local(h,"t3"); await sleep(); h.instance.dispose(); deep(rpcCalls(h,"cancel").map(p=>p.threadId),["t1","t2","t3"]);
});
test("P1-05: thread switch clears rewrite/forget/bubble drafts and stale copy-preview", async () => {
  const h=createHarness(); h.mountComposer({editorOpts:{text:"用户正在写的东西"}}); await mountPlugin(h);
  input(h,"RewriteText","A线程草稿"); input(h,"ForgetTerm","A要忘的词"); const el=pane(h); local(h,"t2"); await sleep();
  excludes(el.innerHTML,"A线程草稿","A要忘的词"); click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"填入主框");
  const gate=deferred(); h.ctx.copyText=async t=>{await gate.promise; h.copied.push(t);};
  primary(h); await sleep(); local(h,"t3"); await sleep(); gate.resolve(); await sleep();
  ok(h.copied.some(t=>t.includes("请补齐并自测"))); excludes(bubble(h).innerHTML,"请补齐并自测");
});
test("P1-06: fill locks to main composer, honours DOM answering markers and editability", async () => {
  const h=await mounted(), {hooks,document}=h, side=mountSide(h);
  const result=hooks.safeFillComposer("侧栏草稿",{document});
  eq(result.filled,false); eq(result.reason,"editor_unavailable"); eq(side.calls.dispatch.length,0);
  const main=h.mountComposer(); eq(hooks.safeFillComposer("主聊草稿",{document}).filled,true);
  eq(main.calls.dispatch.length,1); eq(side.calls.dispatch.length,0); main.shell.remove(); side.wrap.remove();
  for(const [reason,setup] of [
    ["answering_question",m=>m.shell.appendChild(document.createElement("div")).setAttribute("data-testid","composer-question")],
    ["answering_question",m=>m.shell.setAttribute("data-answering-question","true")],
    ["editor_not_editable",m=>m.editor.isEditable=false],["editor_not_editable",m=>m.editorEl.setAttribute("contenteditable","false")],
    ["editor_not_editable",m=>m.view.editable=false],
  ]) {
    const m=h.mountComposer(); setup(m);
    const r=hooks.safeFillComposer("新草稿",{document,editorElement:m.editorEl,answeringQuestion:false});
    eq(r.filled,false); eq(r.reason,reason); eq(m.calls.dispatch.length,0); m.shell.remove();
  }
});
test("P1-06: index fill path does not hard-code answeringQuestion:false over DOM state", async () => {
  const h=createHarness(), m=h.mountComposer(); await mountPlugin(h);
  m.shell.appendChild(h.document.createElement("div")).setAttribute("data-answering-question","true");
  click(h,"analyze"); await sleep(); primary(h); await sleep();
  eq(m.calls.dispatch.length,0); ok(h.copied.some(t=>t.includes("请补齐并自测"))); includes(bubble(h).innerHTML,"AI 正在等你回答");
});
test("P1-07: rule action select renders selected state and resets to Mask after add", async () => {
  const h=await mounted(); input(h,"RuleAction","Block"); input(h,"RulePrefix","internal-");
  const el=pane(h,true); includes(el.innerHTML,'value="Block" selected'); click(h,"rule-add"); await sleep();
  eq(rpcCalls(h,"config:set").at(-1).config.redaction.customRules.at(-1).Prefix.action,"Block");
  includes(el.innerHTML,'value="Mask" selected'); excludes(el.innerHTML,'value="Block" selected');
});
async function queued(action, issue) {
  const gate=deferred(); let count=0;
  const h=await mounted(async(a,p)=>{if(a==="companion:"+action && ++count===1) await gate.promise; return defaultRpc(a,p);});
  issue(h); await sleep(); eq(count,1); gate.resolve(); await sleep(); eq(count,2); return rpcCalls(h,action);
}
test("P1-08: sequential forget writes with different terms both execute in order", async () => {
  const writes=await queued("ledger:forget",h=>{
    h.actions.click["companion-ledger-forget"]({dataset:{term:"AAA"}});
    input(h,"ForgetTerm","BBB"); click(h,"ledger-forget-term");
  });
  deep(writes.map(p=>p.term),["AAA","BBB"]);
});
test("P1-08: back-to-back config:set writes both execute, never merged away", async () => {
  const writes=await queued("config:set",h=>{change(h,"Skin","claude-pixel"); change(h,"Timeout","9");});
  eq(writes[0].config.skin,"claude-pixel"); eq(writes[1].config.timeoutSecs,9);
});
test("P1-09: supervise start/stop release busy and immediately re-render enabled buttons", async () => {
  const h=await mounted(), el=pane(h);
  for(const [act,next,label] of [["start","stop","停止连续监工"],["stop","start","开启连续监工"]]) {
    click(h,"supervise-"+act); await sleep(); includes(el.innerHTML,label);
    assert.doesNotMatch(el.innerHTML,new RegExp('data-action="companion-supervise-'+next+'"[^>]*disabled'));
  }
});
const candidate=(sequence,state="candidate_done")=>({supervising:true,sync:{sequence,state,changed:1,blocked:0},analyzedThrough:5,revision:3,rounds:0,muted:false,lastMessageAtMs:Date.now()});
test("P1-09: L1 foreground stays read-only across refresh and task completion", async () => {
  let seq=10, count=0;
  const h=createHarness({rpcHandler:(a,p)=>{
    if(a.endsWith("thread:state")) return candidate(seq);
    if(a.endsWith(":analyze")) count++;
    return defaultRpc(a,p);
  }});
  const composer=h.mountComposer(); await mountPlugin(h);
  eq(rpcCalls(h,"analyze").length,0);
  eq(bubble(h).innerHTML,""); eq(composer.calls.dispatch.length,0);
  click(h,"refresh"); await sleep(); eq(rpcCalls(h,"analyze").length,0); seq++;
  for(const isRunning of [true,false]) h.fireWindow("t3-hud-task-runtime",{taskRuntime:{isRunning}});
  await sleep(800); eq(rpcCalls(h,"analyze").length,0); eq(count,0); eq(rpcCalls(h,"tab:predict").length,0);
});
test("P1-09: waiting_user opens locally without translation; muted/supervising-off stay silent", async () => {
  for(const state of [candidate(8,"waiting_user"),{...candidate(8),muted:true},{...candidate(8),supervising:false}]) {
    const h=await mounted((a,p)=>a.endsWith("thread:state")?state:!state.supervising&&a.endsWith("supervise:start")?{ok:true,supervising:false}:defaultRpc(a,p));
    eq(rpcCalls(h,"analyze").length,0);
    eq(Boolean(bubble(h).querySelector('[data-bubble-action="discussion-submit"]')),state.sync.state==="waiting_user"); h.instance.dispose();
  }
});
test("P1-10: backend switch clears stale route then refetches companion:status", async () => {
  const gate=deferred(); let count=0;
  const h=await mounted(async(a,p)=>{
    if(a!=="companion:status") return defaultRpc(a,p);
    if(++count===1) return {...defaultRpc(a,p),route:{routeKind:"direct_meta_subscription",billingNote:"旧底座无按量扣费"}};
    await gate.promise; return {...MODELS[4],route:{...ROUTE,billingNote:"新底座计费说明"}};
  });
  const el=pane(h,true); includes(el.innerHTML,"旧底座无按量扣费"); change(h,"Backend","claude-code"); await sleep();
  excludes(el.innerHTML,"旧底座无按量扣费"); eq(count,2); gate.resolve(); await sleep(); includes(el.innerHTML,"新底座计费说明");
});
test("NOTE-1: maxRounds floors at 1; backend switch without models uses paired static default", async () => {
  const h=await mounted((a,p)=>a.endsWith("models:list")?{models:[]}:defaultRpc(a,p));
  change(h,"MaxRounds","0"); await sleep(); change(h,"Backend","claude-code"); await sleep();
  const [r,b]=rpcCalls(h,"config:set").map(p=>p.config);
  eq(r.supervision.maxRounds,1); eq(b.backend,"claude-code"); ok(MODELS.some(m=>m.backend===b.backend && m.modelId===b.modelId)); ok(b.effort);
});
test("NOTE-2/M6: manual complete stays in bubble as 达标 card (was: clears draft); auto complete stays silent", async () => {
  let count=0;
  const h=await mounted((a,p)=>a.endsWith(":analyze") && ++count===2 ?
    {analysis:{type:"Final",verdict:"complete",text:"这一轮都做完了",refs:[],primary_action:null},revision:3,rounds:1}:defaultRpc(a,p));
  click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"填入主框");
  click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"这一轮达标了","这一轮都做完了",'data-bubble-action="history-fill-draft"'); excludes(bubble(h).innerHTML,'data-bubble-action="primary"');
});
test("NOTE-3: config:get resolving after a thread switch still applies settings", async () => {
  const gate=deferred(), h=await mounted((a,p)=>a.endsWith("config:get")?gate.promise:defaultRpc(a,p));
  local(h,"t2"); await sleep(); gate.resolve({config:{...SETTINGS,skin:"claude-pixel"}}); await sleep();
  includes(pane(h,true).innerHTML,'value="claude-pixel" selected');
});
test("NOTE-4: state classes use same-node selectors; reduced-motion overrides poke", async () => {
  const h=await mounted(), css=h.styles.join("\n");
  includes(css,".t3-comp-lively.t3-comp-state-complete"); excludes(css,".t3-comp-lively .t3-comp-state-complete","ease-out!important");
  const poke=css.indexOf("t3-comp-jelly-poke .55s"); ok(poke>=0 && css.indexOf("prefers-reduced-motion")>poke);
  const {shell}=h.mountComposer(), find=path=>h.hooks.findMainComposerShell(h.document,path);
  eq(find("/"),null); eq(find("/projects/abc"),null); eq(find("/chat/x"),shell);
});
const rpcCalls = (h, action) => h.calls.filter(c => c.action === "companion:" + action).map(c => c.payload);
const click = (h, action, id) => h.actions.click["companion-" + action]({}, id, {});
const change = (h, field, value, checked) => h.actions.change({ target: { name: "companion" + field, value, checked } });
function pane(h, settings = false) {
  const el = h.document.createElement("div");
  (settings ? h.settingsTabs : h.drawerApps).companion.render(el);
  return el;
}
for (const [route, context] of [
  ["/_t3_env_/LOCAL/t1", { threadId: "t1", environmentId: "local" }],
  ["/_t3_env_/local/t1", null], ["/chat/t1", null], ["/chat/t1", { ok: false }],
]) test("R3 P1-01 unverified " + route + " " + JSON.stringify(context), async () => {
  const h = createHarness();
  h.ctx.state.context = context;
  h.ctx.routeKey = () => route;
  await mountPlugin(h);
  assert.equal(scopedCallsAfter(h, 0).length, 0);
  assert.ok(pane(h).innerHTML.includes("等待远端会话身份同步"));
});
test("R3 P1-01 verified local UUID and ordinary host context", async () => {
  const environmentId = "abcdef01-0000-4000-8000-000000000000";
  const h = createHarness({context: {ok:true, threadId:"t1", environmentId}});
  h.ctx.routeKey = () => "/_t3_env_/" + environmentId.toUpperCase() + "/t1";
  await mountPlugin(h);
  assert.equal(rpcCalls(h,"thread:state").length, 1);
  h.ctx.routeKey = () => "/chat/t2";
  switchContext(h,{ok:true,threadId:"t2"});
  await sleep();
  assert.equal(rpcCalls(h,"thread:state").at(-1).threadId, "t2");
});
for (const injected of [false,true]) test("R3 P1-02 remote identity after context clear, injected=" + injected, async () => {
  const h = createHarness();
  h.ctx.routeKey = () => "/_t3_env_/Remote/t1";
  h.ctx.state.context = null;
  const projection = {...fakeRemotePayload(), thread:{id:"t1",environmentId:"Remote",projectId:"p",workspaceId:"w"}};
  if (injected) h.hooks.readRemoteProjection = () => projection;
  else {
    const root = h.document.body.appendChild(h.document.createElement("div"));
    root.id = "root";
    root.__reactContainerTest = {stateNode:{current:{memoizedState:{memoizedState:{projection}}}}};
  }
  await mountPlugin(h);
  click(h,"refresh"); await sleep(); click(h,"analyze"); await sleep();
  assert.deepEqual(scopedCallsAfter(h,0).map(c=>c.action).filter(a=>/thread:|analyze/.test(a)),
    ["companion:thread:reportRemoteProjection","companion:thread:state","companion:analyze"]);
  for (const {payload:p} of scopedCallsAfter(h,0)) {
    assert.deepEqual([p.environmentId,p.projectId,p.worktreeId,p.threadId],["Remote","p","w","t1"]);
    assert.ok(!("projectRoot" in p || "fallbackCwd" in p));
  }
});
test("R3 P1-05 consecutive incomplete scopes discard drafts", async () => {
  const h = createHarness(); await mountPlugin(h);
  const go = threadId => switchContext(h,{threadId,isRemote:true,environmentId:"remote"});
  go("a");
  for (const name of ["companionRewriteText","companionForgetTerm"]) h.actions.input({target:{name,value:"draft-A"}});
  const el = pane(h);
  assert.ok(el.innerHTML.includes("draft-A"));
  go("b");
  assert.ok(!el.innerHTML.includes("draft-A"));
  assert.deepEqual(rpcCalls(h,"cancel").map(p=>p.threadId),["t1"]);
});
for (const switched of [true,false]) test("R3 P1-05 no evidence fallback switched=" + switched, async () => {
  const gate = deferred();
  const h = createHarness({rpcHandler:(a,p)=>a.endsWith("evidence:read") ? gate.promise : defaultRpc(a,p)});
  await mountPlugin(h); click(h,"evidence","ref-A");
  if (switched) switchContext(h,{threadId:"t2",ok:true});
  gate.reject(Object.assign(new Error("cancel"),{code:switched ? "UNAVAILABLE" : "CANCELLED"}));
  await sleep();
  assert.equal(rpcCalls(h,"evidence:read").length,1);
});
test("R3 P1-07 reset and lock rule controls synchronously", async () => {
  const gate = deferred();
  const h = createHarness({rpcHandler:(a,p)=>a.endsWith("config:set") ? gate.promise.then(()=>defaultRpc(a,p)) : defaultRpc(a,p)});
  await mountPlugin(h);
  change(h,"RuleAction","Block");
  const input = value => h.actions.input({target:{name:"companionRulePrefix",value}});
  input("one"); const el = pane(h,true); click(h,"rule-add");
  assert.ok(el.innerHTML.includes('value="Mask" selected') && el.innerHTML.includes('name="companionRulePrefix" value=""'));
  assert.ok(/companion-rule-add"[^>]*disabled/.test(el.innerHTML));
  input("two"); click(h,"rule-add"); gate.resolve(); await sleep();
  assert.equal(rpcCalls(h,"config:set").length,1);
  assert.equal(rpcCalls(h,"config:set")[0].config.redaction.customRules[0].Prefix.action,"Block");
});
test("R3 P1-08 minimal nested writes use latest kinds",async()=>{
  const h=createHarness(); await mountPlugin(h);
  change(h,"BlockKinds","EMAIL"); change(h,"CustomWords","word"); change(h,"RedKind-EMAIL","",false);
  change(h,"RedKind-PHONE","",false); change(h,"MaxRounds","4"); change(h,"L2Experimental","",true);
  await sleep();
  assert.deepEqual(JSON.parse(JSON.stringify(rpcCalls(h,"config:set").map(p=>p.config))),[
    {redaction:{blockKinds:["EMAIL"]}},{redaction:{customWords:["word"]}},
    {redaction:{kinds:{EMAIL:false}}},{redaction:{kinds:{EMAIL:false,PHONE:false}}},
    {supervision:{maxRounds:4}},{supervision:{l2AutoSendExperimental:true}}]);
});
test("R3 P1-08 latest CAS revision and conflict retry hint",async()=>{
  let revision=3;
  const h=createHarness({rpcHandler:(a,p)=>{
    if(a.endsWith("ledger:confirm")) return p.id==="conflict" ? {ok:false,code:"REVISION_CONFLICT"} : {revision:++revision};
    return {...defaultRpc(a,p),revision};
  }});
  await mountPlugin(h); const el=pane(h);
  for(const id of ["one","two","conflict"]) click(h,"ledger-confirm",id);
  await sleep();
  assert.deepEqual(rpcCalls(h,"ledger:confirm").map(p=>p.baseRevision),[3,4,5]);
  assert.ok(el.innerHTML.includes("请再确认一次"));
});
test("R3 P1-09 B candidate is not blocked by the same sequence pending in A", async t => {
  const gate = deferred();
  const h = createHarness({rpcHandler: async (a, p) => {
    if (!a.endsWith("thread:state")) return defaultRpc(a, p);
    if (p.threadId === "t1") await gate.promise;
    return { ...defaultRpc(a, p), supervising: true, tabSuggestion: { sequence: 5, text: "预热-" + p.threadId } };
  }});
  const m = h.mountComposer(); h.instance = await mountPlugin(h); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  local(h, "t2"); await flushRpc(); includes(ghostAt(h)?.textContent ?? "", "预热-t2");
  gate.resolve(); await flushRpc(); includes(ghostAt(h)?.textContent ?? "", "预热-t2");
  eq(rpcCalls(h, "analyze").length + rpcCalls(h, "tab:predict").length, 0);
});
for (const pending of [true,false]) test("R3 P1-10 force status and repaint pending=" + pending,async()=>{
  const old=deferred(), fresh=deferred(); let n=0;
  const h=createHarness({rpcHandler:(a,p)=>a.endsWith(":status") ? (++n===1 ? old : fresh).promise : defaultRpc(a,p)});
  if(!pending) old.resolve(defaultRpc("companion:status"));
  await mountPlugin(h); const el=pane(h,true);
  change(h,pending?"Backend":"Model",pending?"claude-code":"muse-ember-1.0"); await sleep();
  assert.equal(n,2); assert.ok(!el.innerHTML.includes("按代理账单") && el.innerHTML.includes("正在刷新底座路由状态"));
  fresh.resolve({backend:pending?"claude-code":"muse-code",modelId:pending?MODELS[4].modelId:MODELS[1].modelId,route:{...ROUTE,billingNote:"fresh"}});
  await sleep(); old.resolve(defaultRpc("companion:status")); await sleep();
  assert.ok(el.innerHTML.includes("fresh") && !el.innerHTML.includes("按代理账单"));
});
test("R3 NOTE1 provider turns alone never authoritative",()=>{
  assert.equal(createHarness().hooks.buildRemoteProjectionPayload({threadId:"t1",providerTurns:[]},"t1"),null);
});
test("R3 NOTE1 fallback sequence stable until content changes",async()=>{
  const build=createHarness().hooks.buildRemoteProjectionPayload;
  const p={threadId:"t1",messages:[]}; const first=build(p,"t1").sequence;
  await sleep(); assert.equal(build(p,"t1").sequence,first);
  p.running=true; assert.ok(build(p,"t1").sequence>first);
});
test("R3 NOTE2 config invalidates remote report",async()=>{
  const h=createHarness({context:{remote:true,environmentId:"env",projectId:"p",worktreeId:"w",threadId:"t1"}});
  h.hooks.readRemoteProjection=()=>fakeRemotePayload();
  await mountPlugin(h); change(h,"Timeout","20"); await sleep(); click(h,"analyze"); await sleep();
  assert.equal(rpcCalls(h,"thread:reportRemoteProjection").length,2);
  assert.equal(rpcCalls(h,"analyze").length,1);
});
test("R3 NOTE3 missing and unknown claim statuses inferred",async()=>{
  const h=createHarness({rpcHandler:(a,p)=>a.endsWith("ledger:list")?{claims:[undefined,"other"].map((status,i)=>({...CLAIM_EVIL,id:String(i),status}))}:defaultRpc(a,p)});
  await mountPlugin(h); const html=pane(h).innerHTML;
  assert.ok(!html.includes("companion-ledger-confirm")); assert.equal(html.match(/推断/g)?.length,2);
});
test("R3 NOTE4 settings focus survives asynchronous refresh",async()=>{
  const h=createHarness(); await mountPlugin(h); const el=pane(h,true);
  const field=el.querySelector('[name="companionCustomWords"]'); field.focus(); field.value="editing";
  click(h,"refresh"); await sleep();
  assert.ok(el.querySelector('[name="companionCustomWords"]')===field);
  h.document.activeElement=null; click(h,"refresh"); await sleep();
  assert.ok(el.querySelector('[name="companionCustomWords"]')!==field);
});
test("R3 P1-02 delayed identity clears hint and is cancelled when leaving", async () => {
  const h = createHarness(); h.ctx.state.context = null; h.ctx.routeKey = () => "/_t3_env_/remote/t1";
  await mountPlugin(h); const drawer = pane(h);
  const ids={threadId:"t1",environmentId:"remote",projectId:"p",worktreeId:"w"};
  h.hooks.readRemoteProjection=()=>({...ids,providerTurns:[]}); click(h,"refresh"); await sleep();
  includes(drawer.innerHTML,hint); eq(rpcCalls(h,report).length,0);
  h.hooks.readRemoteProjection=()=>({...fakeRemotePayload(),...ids});
  click(h,"refresh"); await sleep();
  assert.ok(!drawer.innerHTML.includes("等待远端会话身份同步"));
  h.ctx.routeKey = () => "/chat/t2"; switchContext(h,{threadId:"t2",ok:true});
  assert.deepEqual(rpcCalls(h,"cancel").map(p=>p.threadId),["t1"]);
});
test("R3 P1-10 active backend select does not preserve stale route",async()=>{
  const gate=deferred(); let first=true;
  const h=createHarness({rpcHandler:(a,p)=>{
    if (a.endsWith(":status")) { if (!first) return gate.promise; first=false; }
    return defaultRpc(a,p);
  }});
  await mountPlugin(h); const el=pane(h,true);
  const select=el.appendChild(h.document.createElement("select")); select.setAttribute("name","companionBackend"); select.focus();
  change(h,"Backend","claude-code"); await sleep();
  assert.ok(!el.innerHTML.includes("按代理账单") && el.innerHTML.includes("正在刷新底座路由状态"));
  gate.resolve({backend:"claude-code",route:{...ROUTE,billingNote:"fresh"}}); await sleep();
  assert.ok(el.innerHTML.includes("fresh"));
});
test("R3 P1-08 conflict bypasses pending stale ledger read", async () => {
  const gate=deferred(); let reads=0;
  const h=await mounted((a,p)=>{
    if(a.endsWith("ledger:list") && ++reads===2) return gate.promise;
    if(a.endsWith("ledger:confirm")) return {ok:false,code:"REVISION_CONFLICT"};
    return defaultRpc(a,p);
  });
  const el=pane(h); click(h,"refresh"); click(h,"ledger-confirm","c1"); await sleep();
  eq(reads,3); includes(el.innerHTML,"请再确认一次"); gate.resolve({revision:1,claims:[]}); await sleep();
  includes(el.innerHTML,"红线禁令","请再确认一次");
});
test("M5: workspaceSummary narrowing + drawer project awareness escapes branch/planTitle (XSS)", async () => {
  const evil={branch:"feat/<img src=x onerror=alert(1)>",headShort:"a1b2c3d",dirtyFiles:3,planTitle:"<script>alert(1)</script>计划",planCompleted:2,planTotal:5,siblingThreads:4};
  const h=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),workspaceSummary:evil}:defaultRpc(a,p));
  const html=pane(h).innerHTML;
  includes(html,"项目感知","a1b2c3d","改动 3 个文件","计划 2/5","同项目会话 4 个","&lt;img src=x onerror=alert(1)&gt;","&lt;script&gt;alert(1)&lt;/script&gt;计划");
  excludes(html,"<img src=x onerror=alert(1)>","<script>alert(1)</script>","仅聊天级隔离");
});
test("M5: malformed workspaceSummary coerces safely; null/missing renders remote isolation hint", async () => {
  const bad={branch:123,headShort:{},dirtyFiles:"x",planTitle:false,planCompleted:Infinity,planTotal:undefined,siblingThreads:null};
  const h1=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),workspaceSummary:bad}:defaultRpc(a,p));
  const html1=pane(h1).innerHTML;
  includes(html1,"项目感知","非 Git 目录","工作区干净","计划 0/0","同项目会话 0 个");
  excludes(html1,"[object Object]","NaN","Infinity");
  for(const ws of [null,undefined]) {
    const h=await mounted((a,p)=>{
      if(!a.endsWith("thread:state")) return defaultRpc(a,p);
      const base=defaultRpc(a,p); if(ws===undefined) delete base.workspaceSummary; else base.workspaceSummary=null; return base;
    });
    const html=pane(h).innerHTML;
    includes(html,"项目感知","仅聊天级隔离（远端不读本机文件）"); excludes(html,"非 Git 目录","工作区干净");
  }
  const clean={branch:null,headShort:null,dirtyFiles:0,planTitle:null,planCompleted:0,planTotal:0,siblingThreads:0};
  const h2=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),workspaceSummary:clean}:defaultRpc(a,p));
  includes(pane(h2).innerHTML,"非 Git 目录","工作区干净");
});

// ---- M6: Demo bubble / micro-pill / Ask / advisor radar / handoff brief ----
const bubbleAction=(h,action)=>{
  const root=bubble(h);
  let t=root.querySelector(`[data-bubble-action="${action}"]`);
  if(!t && action==="view-steward") {
    const mem=root.querySelectorAll('[data-bubble-action="nav-page"]').find(el=>el.getAttribute("data-page")==="memory");
    ok(mem,"missing memory nav-page");
    root.dispatch("click",{target:mem});
    const raw=root.querySelector('[data-bubble-action="studio-raw-memory-toggle"]');
    if(raw && !root.innerHTML.includes("t3-comp-memory-book")) root.dispatch("click",{target:raw});
    return;
  }
  if(!t && action==="view-chat") {
    const ch=root.querySelectorAll('[data-bubble-action="nav-page"]').find(el=>el.getAttribute("data-page")==="chat");
    ok(ch,"missing chat nav-page");
    root.dispatch("click",{target:ch});
    return;
  }
  if(!t && action==="wiki-panorama-open") { syntheticAction(h,action); return; }
  ok(t,"missing bubble action "+action);
  root.dispatch("click",{target:t});
};
const syntheticAction=(h,action)=>{const t=h.document.createElement("button"); t.setAttribute("data-bubble-action",action); bubble(h).dispatch("click",{target:t});};
const openBubble=h=>{const host=h.document.getElementById("t3-comp-mascot-host"); if(h.hooks.findMainComposerShell(h.document)) host.hidden=false; const b=host.querySelector(".t3-comp-mascot-btn"); ok(b); b.dispatch("click",{target:b});};
const ensureBubbleOpen=h=>{if(!bubble(h).innerHTML.includes("t3-comp-topbar")) openBubble(h);};
const bubbleInput=h=>bubble(h).querySelector('[data-bubble-input="true"]');
const setBubbleInput=(h,value)=>{const el=bubbleInput(h); ok(el,"missing bubble input"); el.value=value; bubble(h).dispatch("input",{target:el}); return el;};
const submitBubble=(h,el,extra={})=>bubble(h).dispatch("keydown",{target:el,key:"Enter",isComposing:false,shiftKey:false,preventDefault(){},...extra});
const microPill=h=>h.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-micro-pill");
const cssOf=h=>h.styles.join("\n");
test("M6 CSS: 392px white-tail bubble, blue pill primary, micro-pill left of host, no route jargon in bubble", async () => {
  const h=await mounted(), css=cssOf(h);
  includes(css,".t3-comp-bubble","width:392px","max-width:calc(100vw - 48px)",".t3-comp-bubble::after","#1d4ed8","border-radius:999px",
    ".t3-comp-micro-pill","right:calc(100% + 6px)","bottom:10px",".t3-comp-bubble-tag.is-advisor",".t3-comp-bubble-tag.is-ask");
  ok(css.indexOf("t3-comp-jelly-poke .55s")>=0 && css.indexOf("prefers-reduced-motion")>css.indexOf("t3-comp-jelly-poke .55s"));
  h.mountComposer(); openBubble(h); await sleep();
  includes(bubble(h).innerHTML,"t3-comp-topbar","侧聊","架构动线","接手与规矩","监工循环","旁听中","⚙","×","随时侧聊探讨，不会发给主会话…",'data-bubble-action="bubble-ask"',"↑");
  excludes(bubble(h).innerHTML,"📊 看现在进度","🔍 验收这一轮","✨ 预测下一步","💬 翻译 AI 提问","🧠 请外援梳理","帮我说清楚","问小助手","● 监工中","○ 开启监工","direct_meta_subscription","local_proxy","anthropic_direct","计费路由代码");
});
test("M6 micro-pill tones: supervising idle/complete hidden, waiting head badge only, missing !", async () => {
  const hint={available:true,triggerReason:"stalled_progress",cooldownRemainingSecs:0,autoRunsUsed:0,maxAutoPerThread:20,threadTurns:5,projectTurns:12,projectSessions:3};
  let mode="idle";
  const h=await mounted((a,p)=>{
    if(a.endsWith("thread:state")) {
      const base={...defaultRpc(a,p),supervising:mode!=="idle",advisorHint:mode==="advisor"?hint:null};
      if(mode==="advisor") base.sync={sequence:5,changed:1,blocked:0,state:"idle"};
      return base;
    }
    if(a.endsWith(":analyze")) return mode==="complete"
      ? {ok:true,analysis:{type:"Final",verdict:"complete",text:"都做完了",refs:[],primary_action:null},revision:3,rounds:1}
      : mode==="waiting" ? {ok:true,analysis:{type:"Final",verdict:"waiting_user",text:"请选方案",refs:[],primary_action:null},revision:3,rounds:1}
      : defaultRpc(a,p);
    return defaultRpc(a,p);
  });
  const pill=()=>microPill(h);
  ok(pill()); eq(pill().hidden,true); eq(pill().textContent,"");
  mode="idle"; click(h,"refresh"); await sleep();
  // supervising variant
  const h2=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),supervising:true,sync:{sequence:5,changed:1,blocked:0,state:"idle"}}:defaultRpc(a,p));
  eq(microPill(h2).hidden,true); eq(microPill(h2).textContent,"");
  mode="waiting"; click(h,"analyze"); await sleep(); eq(pill().hidden,true); eq(pill().textContent,"");
  mode="complete"; click(h,"analyze"); await sleep(); eq(pill().hidden,true); eq(pill().textContent,"");
  mode="idle"; click(h,"analyze"); await sleep(); eq(pill().hidden,false); eq(pill().textContent,"!"); includes(pill().className,"is-warn");
});
test("M6 minimal bubble dispatches director ask, advisor with question, and drawer verdict", async () => {
  const h=await mounted((a,p)=>a.endsWith(":analyze")&&p.mode==="director"
    ? {ok:true,analysis:{type:"Final",verdict:"complete",text:"进度回复",refs:[],primary_action:null},revision:3,rounds:1} : defaultRpc(a,p));
  h.mountComposer(); openBubble(h); await sleep();
  for(const removed of ["quick-progress","quick-check","quick-predict","quick-translate"])
    eq(bubble(h).querySelector(`[data-bubble-action="${removed}"]`),null);
  setBubbleInput(h,"看看现在进度"); bubbleAction(h,"bubble-ask"); await sleep();
  let call=rpcCalls(h,"analyze").at(-1); eq(call.mode,"director"); eq(call.automatic,false); ok(call.text.includes("进度"));
  setBubbleInput(h,"梳理一下缺口"); syntheticAction(h,"quick-advisor"); await sleep();
  const adv=rpcCalls(h,"advisor:run").at(-1); ok(adv); eq(adv.automatic,false); eq(adv.question,"梳理一下缺口");
  includes(bubble(h).innerHTML,"外援深度建议","没有跑偏，先补自测再收尾");
  click(h,"analyze"); await sleep(); eq(rpcCalls(h,"analyze").at(-1).mode,"verdict"); eq(rpcCalls(h,"analyze").at(-1).automatic,false);
});
test("M6 manual loading stays open with cancel; errors become plain bubble text", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{ if(a.endsWith(":analyze")) await gate.promise; return defaultRpc(a,p); });
  h.mountComposer(); openBubble(h); await sleep(); click(h,"analyze"); await sleep(20);
  includes(bubble(h).innerHTML,"正在翻看聊天记录和 Git 改动","取消"); eq(microPill(h).textContent,""); eq(microPill(h).hidden,true);
  bubbleAction(h,"bubble-cancel"); await sleep(); ok(rpcCalls(h,"cancel").length>=1); gate.resolve(); await sleep();
  const h2=await mounted((a,p)=>a.endsWith(":analyze")?{ok:false,code:"REDACTION_BLOCKED",error:"raw-secret-token"}:defaultRpc(a,p));
  h2.mountComposer(); openBubble(h2); await sleep(); click(h2,"analyze"); await sleep();
  includes(bubble(h2).innerHTML,"敏感信息"); excludes(bubble(h2).innerHTML,"raw-secret-token");
});
test("M6 Ask multi-turn (0 history upload, server-owned context), IME guard, thread switch clears, draft survives repaint", async () => {
  const savedTurns=[];
  const h=await mounted((a,p)=>{
    if(a.endsWith("chat:history")) return {ok:true,turns:savedTurns.map(t=>({...t})),total:savedTurns.length};
    if(a.endsWith(":analyze")&&p.mode==="director"){ savedTurns.push({role:"user",text:p.text},{role:"assistant",text:"回复:"+p.text}); return {ok:true,analysis:{type:"Final",verdict:"complete",text:"回复:"+p.text,refs:[],primary_action:null},revision:3,rounds:1}; }
    return defaultRpc(a,p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  let el=setBubbleInput(h,"第一问 <img src=x onerror=alert(1)>");
  submitBubble(h,el,{isComposing:true}); await sleep(); eq(rpcCalls(h,"analyze").length,0);
  submitBubble(h,el); await sleep();
  let call=rpcCalls(h,"analyze").at(-1); eq(call.mode,"director"); eq(Object.hasOwn(call,"history"),false,"history must never be uploaded (server owns context)");
  includes(bubble(h).innerHTML,"回复:第一问","&lt;img src=x onerror=alert(1)&gt;"); excludes(bubble(h).innerHTML,"<img src=x onerror=alert(1)>");
  el=setBubbleInput(h,"第二问"); click(h,"refresh"); await sleep();
  eq(bubbleInput(h).value,"第二问");
  submitBubble(h,bubbleInput(h)); await sleep();
  call=rpcCalls(h,"analyze").at(-1);
  eq(Object.hasOwn(call,"history"),false); includes(bubble(h).innerHTML,"回复:第二问","第一问");
  local(h,"t2"); await sleep(); ensureBubbleOpen(h); await sleep();
  el=setBubbleInput(h,"新线程问题"); submitBubble(h,el); await sleep();
  eq(Object.hasOwn(rpcCalls(h,"analyze").at(-1),"history"),false);
});
test("M6 bubble rewrite stays in bubble (no openDrawer); retired quick-settings replaced by settings pane (no openSettings until ⚙)", async () => {
  let drawerOpens=0, settingsOpens=0;
  const h=await mounted(); h.ctx.openDrawer=()=>{drawerOpens++;}; h.ctx.openSettings=()=>{settingsOpens++;};
  h.mountComposer(); openBubble(h); await sleep();
  input(h,"RewriteText","帮我把话说专业点"); click(h,"rewrite-submit"); await sleep();
  const rw=h.calls.filter(c=>c.action==="companion:rewrite").at(-1); ok(rw); eq(rw.payload.text,"帮我把话说专业点"); eq(drawerOpens,0);
  includes(bubble(h).innerHTML,"改写好了","填入主框");
  excludes(bubble(h).innerHTML,"t3-comp-quick-settings"); eq(settingsOpens,0);
  bubble(h).dispatch("change",{target:{dataset:{bubbleSetting:"livelyMotion"},checked:false,value:"on",getAttribute() { return null; }}});
  await sleep(); eq(rpcCalls(h,"config:set").at(-1).config.livelyMotion,false);
  change(h,"Backend","claude-code"); await sleep(); const cfg=rpcCalls(h,"config:set").at(-1).config; eq(cfg.backend,"claude-code"); ok(cfg.modelId);
  navPage(h,"settings"); await sleep(); eq(settingsOpens,0);
  includes(bubble(h).innerHTML,'data-studio-setting="backend"','data-bubble-action="open-drawer-settings"');
  bubbleAction(h,"open-drawer-settings"); await sleep(); eq(settingsOpens,1);
});
test("M6 auto advisor radar retired: hint never auto-fires, gates muted/remote; manual remote blocked in bubble", async () => {
  const hint={available:true,triggerReason:"stalled_progress",cooldownRemainingSecs:0,autoRunsUsed:0,maxAutoPerThread:20,threadTurns:5,projectTurns:12,projectSessions:3};
  const ts={...defaultRpc("companion:thread:state",{}),supervising:true,sync:{sequence:5,changed:1,blocked:0,state:"idle"},analyzedThrough:5,advisorHint:hint};
  const h=await mounted((a,p)=>a.endsWith("thread:state")?ts:defaultRpc(a,p));
  await sleep(30);
  const runs=rpcCalls(h,"advisor:run"); eq(runs.length,0);
  eq(microPill(h).hidden,true); eq(microPill(h).textContent,""); excludes(bubble(h).innerHTML,"外援深度建议");
  click(h,"refresh"); await sleep(); eq(rpcCalls(h,"advisor:run").length,0);
  for(const variant of [{...ts,muted:true},{...ts,advisorHint:null}]) {
    const hx=await mounted((a,p)=>a.endsWith("thread:state")?variant:defaultRpc(a,p)); await sleep(20);
    eq(rpcCalls(hx,"advisor:run").length,0);
  }
  const hr=await mounted(); hr.mountComposer(); openBubble(hr); await sleep();
  hr.hooks.readRemoteProjection=()=>fakeRemotePayload();
  switchContext(hr,{remote:true,environmentId:"env-9",projectId:"p1",worktreeId:"w1",threadId:"t1"}); await sleep();
  openBubble(hr); await sleep(); syntheticAction(hr,"quick-advisor"); await sleep();
  eq(rpcCalls(hr,"advisor:run").length,0); includes(bubble(hr).innerHTML,"仅本机");
});
test("M6 brief drawer: details-folded jargon, refresh/promote/dismiss/copy, promote-from-ledger, XSS escaped", async () => {
  const evilBrief={...BRIEF,confirmedRules:[{id:"rule-e",text:"别动 <script>alert(1)</script> 老数据",kind:"prohibition",polarity:"forbid"}],openGaps:[{id:"gap-e",text:"漏 <img src=x onerror=alert(1)>",kind:"gap",polarity:"allow"}]};
  const strategy = strategyFixture(evilBrief);
  const h=await mounted((a,p)=>a.includes(":strategy:")?strategy(a,p):a.endsWith("brief:get")?{ok:true,brief:evilBrief,markdown:"# 交接 <script>x</script>"}:defaultRpc(a,p));
  const el=pane(h), html=el.innerHTML;
  excludes(html,"项目进度交接本","刷新交接本","一键复制交接单");
  includes(html,"升进项目交接本");
  h.mountComposer(); openBubble(h); bubbleAction(h, "view-steward");
  includes(bubble(h).innerHTML,"别动 &lt;script&gt;alert(1)&lt;/script&gt; 老数据","漏 &lt;img src=x onerror=alert(1)&gt;");
  excludes(bubble(h).innerHTML,"<script>alert(1)</script>","<img src=x onerror=alert(1)>");
  excludes(html,"<script>alert(1)</script>","<img src=x onerror=alert(1)>");
  ok(html.includes('<details class="t3-comp-details">')); ok(html.indexOf("高级状态与技术参数")<html.indexOf("同步水位"));
  click(h,"brief-refresh"); await sleep(); eq(rpcCalls(h,"brief:refresh").length,0); ok(rpcCalls(h,"strategy:apply").some(p=>p.op==="packHandoff"));
  h.actions.input({target:{name:"companionBriefRule",value:"新增长期规矩"}}); click(h,"brief-promote-text"); await sleep();
  eq(rpcCalls(h,"strategy:apply").at(-1).item.text,"新增长期规矩");
  click(h,"brief-promote-claim","c1"); await sleep(); eq(rpcCalls(h,"strategy:apply").at(-1).item.text,CLAIM_EVIL.text);
  click(h,"brief-dismiss","rule-e"); await sleep(); eq(rpcCalls(h,"strategy:apply").at(-1).id,"rule-e");
  click(h,"brief-copy"); await sleep(); ok(h.copied.some(t=>t.includes("老数据")));
});
test("M6 bubble handoff fills or copies markdown locally; settings advisor clamps", async () => {
  const h=await mounted(); h.mountComposer(); openBubble(h); await sleep();
  click(h,"brief-refresh"); await sleep(); click(h,"brief-copy"); await sleep();
  eq(rpcCalls(h,"brief:refresh").length,0);
  ok(rpcCalls(h,"brief:get").length>=1);
  ok(h.copied.some(t=>t.includes("项目交接单")));
  const el=pane(h,true);
  excludes(el.innerHTML,"外援雷达","自动请外援",'name="companionAdvisorAuto"'); // Wave4B: retired radar form no longer rendered; clamp handlers kept below
  change(h,"AdvisorCooldown","999"); await sleep(); eq(rpcCalls(h,"config:set").at(-1).config.advisor.cooldownMins,240);
  change(h,"AdvisorMaxAuto","999"); await sleep(); eq(rpcCalls(h,"config:set").at(-1).config.advisor.maxAutoPerThread,50);
  change(h,"AdvisorEnabled","",false); await sleep(); eq(rpcCalls(h,"config:set").at(-1).config.advisor.enabled,false);
});
test("M6 auto complete stays silent (no bubble, pill hidden); manual complete card keeps pill hidden", async () => {
  const h=await mounted((a,p)=>{
    if(a.endsWith("thread:state")) return {supervising:true,sync:{sequence:9,state:"candidate_done",changed:1,blocked:0},analyzedThrough:5,revision:3,rounds:0,muted:false,lastMessageAtMs:Date.now()};
    if(a.endsWith(":analyze")) return {ok:true,analysis:{type:"Final",verdict:"complete",text:"都做完了",refs:[],primary_action:null},revision:3,rounds:1};
    return defaultRpc(a,p);
  });
  await sleep(30); eq(rpcCalls(h,"analyze").length,0); eq(bubble(h).innerHTML,""); eq(microPill(h).hidden,true); eq(microPill(h).textContent,"");
  click(h,"analyze"); await sleep(30); includes(bubble(h).innerHTML,"这一轮达标了","都做完了"); eq(microPill(h).hidden,true); eq(microPill(h).textContent,"");
});
test("M6 title button prefers in-place bubble when composer anchored, falls back to drawer without", async () => {
  const h=await mounted(); let opens=0; h.ctx.openDrawer=()=>{opens++;};
  const btn=h.ctx.titleSlot.querySelector("button");
  btn.dispatch("click",{target:btn}); await sleep(); eq(opens,1); ok(bubble(h).innerHTML==="");
  h.mountComposer(); h.document.getElementById("t3-comp-mascot-host").hidden=false;
  btn.dispatch("click",{target:btn}); await sleep(); eq(opens,1); ok(bubble(h).innerHTML.includes("技术总监"));
});
// ---- M6 R1 blind-review fixes (Astra xhigh P1-01..05 + NOTE1..3) ----
test("M6R1 P1-01: cancelled late analyze/advisor/handoff packets never fill, refetch or repaint", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{ if(a.endsWith(":analyze")) await gate.promise; return defaultRpc(a,p); });
  const comp=h.mountComposer(); openBubble(h); await sleep();
  click(h,"analyze"); await sleep(20);
  includes(bubble(h).innerHTML,"正在翻看聊天记录和 Git 改动");
  bubbleAction(h,"bubble-cancel"); await sleep();
  gate.resolve(); await sleep(30);
  excludes(bubble(h).innerHTML,"一键填入","正在翻看");
  eq(comp.calls.dispatch.length,0);
  const gate2=deferred();
  const h2=await mounted(async(a,p)=>{ if(a.endsWith("advisor:run")) await gate2.promise; return defaultRpc(a,p); });
  h2.mountComposer(); openBubble(h2); await sleep();
  syntheticAction(h2,"quick-advisor"); await sleep(20);
  bubbleAction(h2,"bubble-cancel"); await sleep();
  gate2.resolve(); await sleep(30);
  excludes(bubble(h2).innerHTML,"外援深度建议","没有跑偏，先补自测再收尾");
  eq(rpcCalls(h2,"advisor:run").length,1);
  const gate3=deferred(), strat3=strategyFixture();
  const h3=await mounted(async(a,p)=>{ if(a.endsWith("strategy:apply")&&p.op==="packHandoff") await gate3.promise; if(a.includes(":strategy:")) return strat3(a,p); return defaultRpc(a,p); });
  const comp3=h3.mountComposer(); openBubble(h3); await sleep();
  bubbleAction(h3,"view-steward"); await sleep();
  w3bClick(h3,w3bBtn(h3,"memory-pack-toggle","data-rule-id","rule-1"),"check rule-1"); await sleep();
  bubbleAction(h3,"memory-pack-selected"); await sleep(20);
  local(h3,"t2"); await sleep(30); openBubble(h3); await sleep();
  gate3.resolve(); await sleep(30);
  eq(comp3.calls.dispatch.length,0);
  ok(!h3.copied.some(t=>t.includes("千万别动老数据")));
  excludes(bubble(h3).innerHTML,"项目交接单已备好","战略卡交底包已备好");
  eq(rpcCalls(h3,"brief:refresh").length,0);
  const gateR=deferred();
  const hr=await mounted(async(a,p)=>{ if(a==="companion:thread:reportRemoteProjection") await gateR.promise; return defaultRpc(a,p); });
  hr.hooks.readRemoteProjection=()=>fakeRemotePayload();
  switchContext(hr,{remote:true,environmentId:"env-9",projectId:"p1",worktreeId:"w1",threadId:"t1"}); await sleep();
  hr.mountComposer(); openBubble(hr); await sleep();
  const analyzeBefore=rpcCalls(hr,"analyze").length;
  click(hr,"analyze"); await sleep(20);
  bubbleAction(hr,"bubble-cancel"); await sleep();
  gateR.resolve(); await sleep(30);
  eq(rpcCalls(hr,"analyze").length,analyzeBefore);
});
test("M6R1 P1-02: double advisor click emits once; double brief-refresh dedupes and never calls retired brief:refresh", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{ if(a.endsWith("advisor:run")) await gate.promise; return defaultRpc(a,p); });
  h.mountComposer(); openBubble(h); await sleep();
  syntheticAction(h,"quick-advisor"); await sleep(20);
  eq(bubble(h).querySelector('[data-bubble-action="bubble-ask"]').disabled,true);
  bubbleAction(h, "nav-page");
  // M6R1 P1-02 checks double advisor/handoff dedupe with busy state; open settings/chat cleanly.
  syntheticAction(h,"quick-advisor"); click(h,"analyze"); click(h,"brief-refresh"); await sleep();
  eq(rpcCalls(h,"advisor:run").length,1); eq(rpcCalls(h,"analyze").length,0); eq(rpcCalls(h,"brief:refresh").length,0);
  bubbleAction(h,"bubble-cancel"); await sleep(); gate.resolve(); await sleep(30);
  excludes(bubble(h).innerHTML,"外援深度建议");
  const gate2=deferred(); const gateA=deferred(); const strat2=strategyFixture(); let packCalls=0;
  const h2=await mounted(async(a,p)=>{
    if(a.endsWith("strategy:apply")&&p.op==="packHandoff"){ packCalls++; await gate2.promise; return strat2(a,p); }
    if(a.includes(":strategy:")) return strat2(a,p);
    if(a.endsWith(":analyze")) await gateA.promise;
    return defaultRpc(a,p);
  });
  h2.mountComposer(); openBubble(h2); await sleep();
  click(h2,"brief-refresh"); await sleep(20);
  click(h2,"brief-refresh"); await sleep(20);
  eq(packCalls,1);
  click(h2,"analyze"); await sleep(20);
  includes(bubble(h2).innerHTML,"取消");
  bubbleAction(h2,"bubble-cancel"); await sleep();
  gate2.resolve(); gateA.resolve(); await sleep(40);
  eq(rpcCalls(h2,"brief:refresh").length,0);
  eq(rpcCalls(h2,"strategy:apply").filter(p=>p.op==="packHandoff").length,1);
});
test("M6R1 P1-03: Ask submit clears DOM+draft; background repaint keeps same input node; auto complete keeps open bubble", async () => {
  const h=await mounted((a,p)=>a.endsWith(":analyze")&&p.mode==="director"
    ? {ok:true,analysis:{type:"Final",verdict:"complete",text:"回复:"+p.text,refs:[],primary_action:null},revision:3,rounds:1} : defaultRpc(a,p));
  h.mountComposer(); openBubble(h); await sleep();
  const input0=bubbleInput(h); ok(input0);
  setBubbleInput(h,"第一问");
  click(h,"refresh"); await sleep();
  eq(bubbleInput(h),input0);
  eq(bubbleInput(h).value,"第一问");
  submitBubble(h,bubbleInput(h)); await sleep();
  eq(bubbleInput(h).value,"");
  eq(bubbleInput(h),input0);
  const before=rpcCalls(h,"analyze").length;
  bubbleAction(h,"bubble-ask"); await sleep();
  eq(rpcCalls(h,"analyze").length,before);
  setBubbleInput(h,"编辑中别动");
  navPage(h,"arch"); await sleep();
  navPage(h,"chat"); await sleep();
  eq(bubbleInput(h),input0); eq(bubbleInput(h).value,"编辑中别动");
  let seq=9;
  const h2=await mounted((a,p)=>{
    if(a.endsWith("thread:state")) return {supervising:true,sync:{sequence:seq,state:"candidate_done",changed:1,blocked:0},analyzedThrough:5,revision:3,rounds:0,muted:false};
    if(a.endsWith(":analyze")) return {ok:true,analysis:{type:"Final",verdict:"complete",text:"都做完了",refs:[],primary_action:null},revision:3,rounds:1};
    return defaultRpc(a,p);
  });
  await sleep(40);
  h2.mountComposer(); openBubble(h2); await sleep();
  includes(bubble(h2).innerHTML,"技术总监");
  seq=10; click(h2,"refresh"); await sleep(60);
  ok(bubbleInput(h2)); includes(bubble(h2).innerHTML,"技术总监");
});
test("M6R1 P1-04: handoff degrade preview title+primaryLabel+draft all handoff even after advisor suggestion", async () => {
  const strat=strategyFixture();
  const h=await mounted((a,p)=>a.endsWith("strategy:apply")&&p.op==="packHandoff"?{ok:true,revision:2,handoffPackage:BRIEF_MARKDOWN}:a.includes(":strategy:")?strat(a,p):defaultRpc(a,p));
  const comp=h.mountComposer({editorOpts:{text:"主框已有字"}});
  openBubble(h); await sleep();
  syntheticAction(h,"quick-advisor"); await sleep();
  includes(bubble(h).innerHTML,"外援深度建议","请补齐自测并说明结果");
  bubbleAction(h,"view-steward"); await sleep();
  w3bClick(h,w3bBtn(h,"memory-pack-toggle","data-rule-id","rule-1"),"check rule-1"); await sleep();
  bubbleAction(h,"memory-pack-selected"); await sleep(60);
  bubbleAction(h,"view-chat"); await sleep();
  includes(bubble(h).innerHTML,"战略卡交底包已备好","一键填入：战略卡交底包","千万别动老数据");
  excludes(bubble(h).innerHTML,"外援深度建议","请补齐自测并说明结果");
  ok(h.copied.some(t=>t.includes("项目交接单")));
  eq(comp.calls.dispatch.length,0);
});
test("M6R1 P1-05: config:set while supervising restores supervise:start; failure honestly drops to off", async () => {
  let serverSupervising=true;
  const h=await mounted((a,p)=>{
    if(a.endsWith("thread:state")) return {...defaultRpc(a,p),supervising:serverSupervising,sync:{sequence:5,changed:1,blocked:0,state:"idle"}};
    if(a.endsWith("config:set")){ serverSupervising=false; return defaultRpc(a,p); }
    if(a.endsWith("supervise:start")){ serverSupervising=true; return {ok:true,supervising:true,maxRounds:2,l2AutoSendExperimental:false}; }
    return defaultRpc(a,p);
  });
  await sleep(10);
  h.mountComposer(); openBubble(h); await sleep();
  includes(pane(h).innerHTML,"L1 连续监工进行中");
  const mark=h.calls.length;
  bubble(h).dispatch("change",{target:{dataset:{bubbleSetting:"livelyMotion"},checked:false,value:"on",getAttribute() { return null; }}});
  await sleep(40);
  const after=h.calls.slice(mark).map(c=>c.action);
  const cfgIdx=after.indexOf("companion:config:set"), supIdx=after.indexOf("companion:supervise:start");
  ok(cfgIdx>=0 && supIdx>cfgIdx,"supervise:start must follow config:set: "+after.join(","));
  eq(serverSupervising,true);
  includes(pane(h).innerHTML,"L1 连续监工进行中");
  let server2=true;
  const h2=await mounted((a,p)=>{
    if(a.endsWith("thread:state")) return {...defaultRpc(a,p),supervising:server2,sync:{sequence:5,changed:1,blocked:0,state:"idle"}};
    if(a.endsWith("config:set")){ server2=false; return defaultRpc(a,p); }
    if(a.endsWith("supervise:start")) return {ok:false,error:{code:"COMPANION_UNAVAILABLE",message:"restore failed secretly"}};
    return defaultRpc(a,p);
  });
  h2.mountComposer(); openBubble(h2); await sleep();
  bubble(h2).dispatch("change",{target:{dataset:{bubbleSetting:"livelyMotion"},checked:false,value:"on",getAttribute() { return null; }}});
  await sleep(40);
  includes(pane(h2).innerHTML,"连续监工未开启");
  excludes(pane(h2).innerHTML,"L1 连续监工进行中");
});
test("M6R1 NOTE1/2/3: stale brief:get discarded, advisor radar counts retired, bubble max-height css", async () => {
  const gate=deferred();
  const newBrief={...BRIEF,confirmedRules:[{id:"rule-new",text:"NEW_BRIEF_MD",kind:"prohibition",polarity:"forbid"}]};
  const strat=strategyFixture(newBrief);
  const h=await mounted(async(a,p)=>{
    if(a.endsWith("brief:get")){ await gate.promise; return {ok:true,brief:BRIEF,markdown:"OLD_STALE_MD"}; }
    if(a.includes(":strategy:")) return strat(a,p);
    return defaultRpc(a,p);
  });
  await sleep(10);
  const el=pane(h);
  click(h,"brief-refresh"); await sleep(30);
  eq(rpcCalls(h,"brief:refresh").length,0);
  ok(rpcCalls(h,"strategy:apply").some(p=>p.op==="packHandoff"));
  gate.resolve(); await sleep(40);
  click(h,"brief-copy"); await sleep(10);
  ok(h.copied.some(t=>t==="NEW_BRIEF_MD"), "stale brief:get must not overwrite the packed handoff markdown");
  excludes(el.innerHTML,"OLD_STALE_MD");
  includes(cssOf(h),".t3-comp-bubble{","max-height:min(560px,calc(100vh - 140px))","display:flex;flex-direction:column",".t3-comp-bubble-scroll{overflow-y:auto;min-height:0;flex:1 1 auto}");
  const hint={available:true,triggerReason:"stalled_progress",cooldownRemainingSecs:0,autoRunsUsed:3,maxAutoPerThread:20,threadTurns:7,projectTurns:12,projectSessions:3};
  const h2=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),supervising:false,advisorHint:hint,sync:{sequence:5,changed:1,blocked:0,state:"idle"}}:defaultRpc(a,p));
  h2.mountComposer(); if (!bubble(h2).innerHTML) openBubble(h2); await sleep();
  excludes(bubble(h2).innerHTML,"本会话 7/10 轮","本会话 3/20 轮");
  includes(bubble(h2).innerHTML,"t3-comp-topbar");
});

const flushRpc = () => new Promise(resolve => setImmediate(resolve));
async function savingWithSupervision(t, initial, startGate, stopGate) {
  const config = deferred();
  let supervising = initial;
  let ready = false;
  const h = await mounted(async (a,p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a,p), supervising: p.threadId === "t1" && supervising };
    if (a.endsWith("config:set")) {
      await config.promise;
      supervising = false; // Saving replaces the service and clears its supervision state.
    }
    if (a.endsWith("supervise:start")) {
      // Keep mount-time / new-thread auto-supervise from mutating the controlled scenario.
      if (!ready || p.threadId !== "t1") return { ok: true, supervising: false, maxRounds: 2, l2AutoSendExperimental: false };
      if (startGate) await startGate.promise;
      supervising = true;
    }
    if (a.endsWith("supervise:stop")) {
      if (stopGate) await stopGate.promise;
      supervising = false;
    }
    return defaultRpc(a,p);
  });
  ready = true;
  const baseline = rpcCalls(h,"supervise:start").length;
  t.after(() => h.instance.dispose());
  h.mountComposer(); openBubble(h);
  const mark = h.calls.length;
  const quick = (bubbleSetting, checked) => bubble(h).dispatch("change", {
    target: { dataset: { bubbleSetting }, checked, value: "on", getAttribute() { return null; } },
  });
  quick("livelyMotion", false);
  await flushRpc();
  eq(rpcCalls(h,"config:set").length, 1);
  return {
    h, config, baseline, toggle: checked => quick("supervising", checked),
    trace: () => h.calls.slice(mark).map(c => c.action),
    check(on) {
      eq(supervising, on);
      includes(pane(h).innerHTML, on ? "L1 连续监工进行中" : "连续监工未开启");
    },
  };
}

for (const entry of ["bubble", "drawer"]) {
  test("M6R3: "+entry+" stop during config:set prevents stale rearm", async t => {
    const { h, config, toggle, trace, check } = await savingWithSupervision(t, true);
    if (entry === "bubble") toggle(false);
    else click(h,"supervise-stop");
    await flushRpc();
    check(false);
    config.resolve();
    await flushRpc();
    deep(trace(), ["companion:config:set", "companion:supervise:stop", "companion:status"]);
    check(false);
  });
}

test("M6R3: enabling during config:set rearms the replacement service", async t => {
  const { h, config, baseline, toggle, check } = await savingWithSupervision(t, false);
  toggle(true);
  await flushRpc();
  check(true);
  config.resolve();
  await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, baseline + 2);
  check(true);
});

test("M6R3: a stop supersedes queued rearm and waits for the in-flight start", async t => {
  const start = deferred();
  const { h, config, toggle, check } = await savingWithSupervision(t, true, start);
  toggle(false); await flushRpc();
  toggle(true); await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, 1);
  config.resolve(); await flushRpc();
  eq(rpcCalls(h,"status").length, 2);
  click(h,"supervise-stop"); await flushRpc();
  eq(rpcCalls(h,"supervise:stop").length, 1);
  start.resolve(); await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, 1);
  eq(rpcCalls(h,"supervise:stop").length, 2);
  check(false);
});

test("M6R3: stop after rearm dispatch runs last even when start is delayed", async t => {
  const start = deferred(), stop = deferred();
  const { h, config, toggle, check } = await savingWithSupervision(t, true, start, stop);
  config.resolve(); await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, 1);
  toggle(false); await flushRpc();
  eq(rpcCalls(h,"supervise:stop").length, 0);
  click(h,"refresh"); await flushRpc();
  check(false);
  start.resolve(); await flushRpc();
  eq(rpcCalls(h,"supervise:stop").length, 1);
  // The stale start response must not repaint the UI while stop is pending.
  includes(pane(h).innerHTML, "连续监工未开启");
  stop.resolve(); await flushRpc();
  check(false);
});

test("M6R3: config:set from the previous thread cannot rearm the new thread", async t => {
  const { h, config, check } = await savingWithSupervision(t, true);
  local(h,"t2"); await flushRpc();
  eq(rpcCalls(h,"thread:state").at(-1).threadId, "t2");
  const startsAfterSwitch = rpcCalls(h,"supervise:start").length;
  config.resolve(); await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, startsAfterSwitch);
  check(false);
});

test("wide claude pixel badge dedup, DEADLINE_EXCEEDED copy, and Wave2 composer-row bubble layout", async () => {
  const h = await mounted();
  const css = cssOf(h);
  const mascotBtnRule = css.match(/(?:^|\n)\.t3-comp-mascot-btn\{([^}]*)\}/)?.[1] ?? "";
  includes(mascotBtnRule, "display:flex", "align-items:flex-end", "justify-content:center");
  const claudeSvgRule = css.match(/\.t3-comp-claude-svg\{([^}]*)\}/)?.[1] ?? "";
  includes(claudeSvgRule, "width:68px", "height:50px", "margin-bottom:10px", "overflow:visible");
  includes(css, ".t3-comp-mascot-badge{", "background:#b45309", ".t3-comp-mascot-badge.is-ask{background:#7c3aed}");
  const thinkDotRule = css.match(/\.t3-comp-lively \.t3-comp-think-dot\{([^}]*)\}/)?.[1] ?? "";
  includes(thinkDotRule, "transform-box:fill-box", "transform-origin:center");
  includes(css, "--t3-comp-link:#1d4ed8", "prefers-color-scheme:dark", "--t3-comp-link:#60a5fa");
  const linkRule = css.match(/\.t3-comp-bubble-link\{([^}]*)\}/)?.[1] ?? "";
  includes(linkRule, "var(--t3-comp-link,#1d4ed8)");
  includes(css, ".t3-comp-lively.t3-comp-state-running .t3-comp-claude-eyes", ".t3-comp-lively.t3-comp-state-verifying .t3-comp-claude-eyes");
  const composerRule = css.match(/\.t3-comp-composer\{([^}]*)\}/)?.[1] ?? "";
  includes(composerRule, "display:flex", "align-items:center", "gap:8px");
  const bubbleInputRule = css.match(/\.t3-comp-composer \.t3-comp-bubble-input\{([^}]*)\}/)?.[1] ?? "";
  includes(bubbleInputRule, "flex:1 1 auto");
  excludes(css, ".t3-comp-bubble-foot{");
  excludes(css, ".t3-comp-ask-row", ".t3-comp-ask-btns");
  h.mountComposer();
  click(h, "analyze"); await sleep();
  const mascotBtn = h.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-mascot-btn");
  includes(mascotBtn.innerHTML, 'class="t3-comp-mascot-badge"');
  change(h, "Skin", "claude-pixel"); await sleep();
  includes(mascotBtn.innerHTML, "t3-comp-mascot-badge-svg", ">!</text>", "#b45309");
  excludes(mascotBtn.innerHTML, "<span", 'class="t3-comp-mascot-badge"');
  if (!bubbleInput(h)) { openBubble(h); await sleep(); }
  const inp0 = bubbleInput(h); ok(inp0);
  includes(bubble(h).innerHTML, 'class="t3-comp-composer"', 'class="t3-comp-bubble-ask"', 'data-bubble-action="open-armory"');
  excludes(bubble(h).innerHTML, 'data-bubble-setting="modelOverride"', 'class="t3-comp-ask-row"', 'class="t3-comp-ask-btns"', 'class="t3-comp-bubble-foot"');
  const composerEl = bubble(h).querySelector(".t3-comp-composer");
  ok(composerEl);
  eq(composerEl.querySelector('[data-bubble-action="bubble-rewrite"]'), null);
  const askBtnEl = composerEl.querySelector('[data-bubble-action="bubble-ask"]');
  ok(askBtnEl && askBtnEl.textContent === "↑");
  eq(inp0.getAttribute("placeholder"), "随时侧聊探讨，不会发给主会话…");
  eq(bubble(h).querySelector('[data-bubble-action="bubble-handoff"]'), null);
  eq(bubble(h).querySelector('[data-bubble-action="open-drawer"]'), null);
  setBubbleInput(h, "保持同一输入节点");
  navPage(h, "arch"); await sleep(); navPage(h, "chat"); await sleep();
  eq(bubbleInput(h), inp0); eq(bubbleInput(h).value, "保持同一输入节点");
  includes(uiSource, "小助手思考超时了，我没自动重试，稍后再试。");
  const hDead = await mounted((a, p) => a.endsWith(":analyze") ? { ok: false, code: "DEADLINE_EXCEEDED", error: "raw-timeout" } : defaultRpc(a, p));
  hDead.mountComposer(); openBubble(hDead); await sleep(); click(hDead, "analyze"); await sleep();
  includes(bubble(hDead).innerHTML, "小助手思考超时了，我没自动重试，稍后再试。");
  excludes(bubble(hDead).innerHTML, "raw-timeout");
});

// ---- M8: autopilot （托管自动连干） ----

test("M8 high-risk draft detection covers commands/git/db/funds/secrets case-insensitively", async () => {
  const { hooks } = await mounted();
  eq(typeof hooks.detectHighRiskDraft, "function");
  for (const text of [
    "rm -rf /tmp/x", "RM -FR build", "rm -rfv dist", "git push origin main", "git push --force", "force push",
    "git reset --hard HEAD", "git push --hard", "DROP TABLE users", "delete from t", "TRUNCATE TABLE t",
    "sudo apt install x", "bash install.sh", "重启 T3", "重启t3", "杀掉 T3", "删除数据库", "清空数据库",
    "清空数据", "删库跑路", "强制推送", "请付款", "转账给他", "退款处理", "打款", "支付一笔", "提现",
    "私钥在这里", "密码是 x", "api_key=1", "access_token", "private_key", "-".repeat(5) + "BEGIN RSA PRIVATE KEY" + "-".repeat(5),
  ]) ok(hooks.detectHighRiskDraft(text), "should block: " + text);
  for (const text of ["请补齐并自测", "运行测试并说明结果", "", "git pull", "删除临时文件并重建索引", "清空缓存后重试"]) {
    eq(hooks.detectHighRiskDraft(text), null, "should allow: " + text);
  }
});

test("M8 defaults sync: effort max, timeout 60, maxRounds 5 clamped 1..20, settings input max=20", async () => {
  const h = await mounted(), hooks = h.hooks;
  eq(typeof hooks.narrowSettings, "function"); eq(typeof hooks.clampMaxRounds, "function"); eq(typeof hooks.clampTimeoutSecs, "function");
  const d = hooks.narrowSettings({});
  eq(d.effort, "max"); eq(d.timeoutSecs, 60); eq(d.supervision.maxRounds, 5); eq(d.supervision.l2AutoSendExperimental, false);
  eq(hooks.clampMaxRounds(0), 1); eq(hooks.clampMaxRounds(1), 1); eq(hooks.clampMaxRounds(20), 20);
  eq(hooks.clampMaxRounds(21), 20); eq(hooks.clampMaxRounds(999), 20); eq(hooks.clampMaxRounds(NaN), 5);
  eq(hooks.clampTimeoutSecs(NaN), 60); eq(hooks.clampTimeoutSecs(0), 1); eq(hooks.clampTimeoutSecs(999), 90);
  const html = pane(h, true).innerHTML;
  includes(html, 'name="companionMaxRounds"', 'min="1"', 'max="20"', "自动连干（3 秒倒计时可急停）", "3 秒倒计时且可一键急停");
});

test("M8 topbar: strategy capsule + autopilot toggle flow (control bar retired)", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep(30);
  includes(bubble(h).innerHTML, "t3-comp-topbar", "侧聊", "接手与规矩", "旁听中");
  excludes(bubble(h).innerHTML, "t3-comp-control-bar", "t3-comp-supervise-bar", "○ 托管模式", "稳健·成熟", "高频·探索", "0/2轮");
  eq(bubble(h).querySelector('[data-bubble-action="cto-mode-milestone"]'), null);
  eq(bubble(h).querySelector('[data-bubble-action="toggle-autopilot"]'), null, "autopilot toggle button retired from topbar");
  syntheticAction(h, "toggle-autopilot"); await sleep(60);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === true));
  ok(rpcCalls(h, "supervise:start").length >= 1);
  includes(bubble(h).innerHTML, "t3-comp-l2-bar", "立即暂停");
  syntheticAction(h, "toggle-autopilot"); await sleep(60);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === false));
  excludes(bubble(h).innerHTML, "t3-comp-l2-bar");
});


test("M8 remote session forbids autopilot mode with inline error and untouched config", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  switchContext(h, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep();
  openBubble(h); await sleep();
  const before = rpcCalls(h, "config:set").filter((p) => p.config?.supervision?.l2AutoSendExperimental === true).length;
  syntheticAction(h,"toggle-autopilot"); await sleep(60);
  includes(bubble(h).innerHTML, "自动托管仅支持本机项目会话，远端会话请使用非托管预测。");
  eq(rpcCalls(h, "config:set").filter((p) => p.config?.supervision?.l2AutoSendExperimental === true).length, before);
});

test("M8 quick-predict pill absent + complete-with-draft predict card; complete-without-draft silent", async () => {
  const tr = (zh) => zh;
  const h0 = await mounted(), hooks = h0.hooks;
  eq(typeof hooks.buildBubbleFromFinal, "function");
  const draftFinal = { type: "Final", verdict: "complete", text: "下一步建议", refs: [], primary_action: { draft_prompt: "请先补回归测试再收尾" } };
  const autoDraft = hooks.buildBubbleFromFinal(draftFinal, "Ember", tr, { automatic: true, mode: "verdict" });
  ok(autoDraft); includes(autoDraft.title, "💡 下一步建议"); excludes(autoDraft.title, "Ember"); eq(autoDraft.tagTone, "is-predict");
  includes(autoDraft.primaryLabel, "一键填入", "请先补回归测试");
  eq(hooks.buildBubbleFromFinal({ ...draftFinal, primary_action: null }, "Ember", tr, { automatic: true, mode: "verdict" }), null);
  const manualPredict = hooks.buildBubbleFromFinal(draftFinal, "Ember", tr, { automatic: false, mode: "predict_next" });
  includes(manualPredict.title, "💡 下一步建议"); excludes(manualPredict.title, "Ember"); eq(manualPredict.tagTone, "is-predict");
  const manualComplete = hooks.buildBubbleFromFinal({ ...draftFinal, primary_action: null }, "Ember", tr, { automatic: false, mode: "verdict" });
  eq(manualComplete.title, "这一轮达标了");
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  excludes(bubble(h).innerHTML, "✨ 预测下一步");
  eq(bubble(h).querySelector('[data-bubble-action="quick-predict"]'), null);
  includes(uiSource, "正在结合项目进度预测你的下一步需求…");
  const h2 = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 9, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() };
    if (a.endsWith(":analyze")) return { ok: true, analysis: draftFinal, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  });
  await sleep(60);
  eq(bubble(h2).innerHTML, ""); eq(rpcCalls(h2, "analyze").length, 0);
  h2.mountComposer(); openBubble(h2); syntheticAction(h2, "quick-predict"); await flushRpc();
  includes(bubble(h2).innerHTML, "💡 下一步建议");
});

test("M8 safeSendComposer fills then clicks main-shell 发送消息 once, never 停止; guards fail-closed", async () => {
  const h = await mounted(), hooks = h.hooks, document = h.document;
  eq(typeof hooks.safeSendComposer, "function"); eq(typeof hooks.findMainSendButton, "function");
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0, stop: 0 };
  const stopBtn = document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
  const sendBtn = document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  eq(hooks.findMainSendButton(document), sendBtn);
  sendBtn.disabled = true; eq(hooks.findMainSendButton(document), null);
  sendBtn.disabled = false; sendBtn.setAttribute("disabled", ""); eq(hooks.findMainSendButton(document), null);
  sendBtn.removeAttribute("disabled"); eq(hooks.findMainSendButton(document), sendBtn);
  const res = await hooks.safeSendComposer("请补齐并自测", { document, editorElement: m.editorEl });
  eq(res.sent, true); eq(res.filled, true); eq(clicks.send, 1); eq(clicks.stop, 0);
  eq(m.calls.dispatch.length, 1); eq(m.calls.dispatch[0].text, "请补齐并自测");
  const risky = await hooks.safeSendComposer("执行 rm -rf / 并截图", { document, editorElement: m.editorEl });
  eq(risky.sent, false); eq(risky.filled, false); eq(risky.reason, "high_risk"); ok(risky.riskReason);
  eq(m.calls.dispatch.length, 1); eq(clicks.send, 1);
  sendBtn.remove(); m.view.state.doc = makeDoc("", false);
  const noBtn = await hooks.safeSendComposer("新的草稿", { document, editorElement: m.editorEl });
  eq(noBtn.sent, false); eq(noBtn.filled, true); eq(noBtn.reason, "send_button_unavailable");
  eq(clicks.send, 1); eq(clicks.stop, 0);
});

test("M8 autopilot controller brakes: remote/waiting/insufficient/empty/rounds/high-risk/typing/stall/maxRounds", async () => {
  const h = await mounted(), hooks = h.hooks;
  eq(typeof hooks.createAutopilotController, "function"); eq(typeof hooks.deriveMicroPill, "function");
  const m = h.mountComposer();
  const sends = []; let escalates = 0, sentCbs = 0, timerSeq = 0;
  const pending = new Map();
  const ctrl = hooks.createAutopilotController({ permit: unitPermit,
    document: h.document, countdownSecs: 2,
    later: (fn) => { const id = ++timerSeq; pending.set(id, fn); return id; },
    cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async (draft) => { sends.push(draft); return { sent: true, filled: true }; },
    onSent: () => sentCbs++, onStallEscalate: () => escalates++,
  });
  const runTimers = () => { let guard = 0; while (pending.size && guard++ < 12) { const [id, fn] = pending.entries().next().value; pending.delete(id); fn(); } };
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent" };
  let r = ctrl.evaluateAndSchedule({ ...base, isRemote: true });
  eq(r.scheduled, false); includes(ctrl.getState().pausedReason, "仅支持本机");
  r = ctrl.evaluateAndSchedule({ ...base, verdict: "waiting_user" });
  eq(r.scheduled, false); includes(ctrl.getState().pausedReason, "等你回答");
  r = ctrl.evaluateAndSchedule({ ...base, verdict: "insufficient_evidence" });
  eq(r.scheduled, false); includes(ctrl.getState().pausedReason, "证据不足");
  r = ctrl.evaluateAndSchedule({ ...base, draft: null });
  eq(r.scheduled, false); includes(ctrl.getState().pausedReason, "没有可自动发送的草稿");
  r = ctrl.evaluateAndSchedule({ ...base, rounds: 5 });
  eq(r.scheduled, false); includes(ctrl.getState().pausedReason, "轮次");
  r = ctrl.evaluateAndSchedule({ ...base, verdict: "complete", draft: "运行 sudo 命令" });
  eq(r.scheduled, false); includes(ctrl.getState().pausedReason, "高风险");
  eq(sends.length, 0); eq(escalates, 0);
  r = ctrl.evaluateAndSchedule(base);
  eq(r.scheduled, true); eq(ctrl.getState().active, true); eq(ctrl.getState().remainingSecs, 2);
  m.editorEl.dispatch("keydown", { key: "a" });
  eq(ctrl.getState().active, false); includes(ctrl.getState().pausedReason, "正在输入");
  runTimers(); eq(sends.length, 0);
  ctrl.reset();
  r = ctrl.evaluateAndSchedule(base);
  eq(r.scheduled, true);
  runTimers(); await sleep(10);
  deep(sends, [FILL_TEMPLATE]); eq(sentCbs, 1); eq(ctrl.getState().active, false);
  r = ctrl.evaluateAndSchedule(base);
  eq(r.scheduled, false); eq(escalates, 0, "retired stall escalation must never fire the advisor callback"); includes(ctrl.getState().pausedReason, "连续 2 轮");
  r = ctrl.evaluateAndSchedule({ ...base, verdict: "complete" });
  eq(r.scheduled, true); ctrl.cancel();
  r = ctrl.evaluateAndSchedule(base);
  eq(r.scheduled, true); eq(escalates, 0); ctrl.dispose();
  eq(hooks.deriveMicroPill({ busyOp: "ask", verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 3, autopilotEnabled: true }).text, "⚡ 3s");
  eq(hooks.deriveMicroPill({ busyOp: null, verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 0, autopilotEnabled: true }), null);
});

const unitPermit = { valid: () => true, claim: async () => ({ attemptId: "owned" }), report: async () => {} };
const FILL_TEMPLATE = "请补齐刚才声明完成但尚未贴出的真实执行结果或测试输出。";
const v3Execution = { type: "Final", schema_version: 3, verdict: "missing_items", execution_intent: "fill_missing_result", text: "自由文本不可执行", refs: [], primary_action: null };
function sessionAttempt(p) {
  const pendingL2 = { attemptId: p.attemptId, sourceSequence: p.sourceSequence, draftDigest: p.draftDigest, state: p.state ?? "claimed" };
  return { ok: true, sessionRevision: p.baseRevision + 1, pendingL2, rounds: p.state === "confirmed" ? 2 : 1 };
}
const m8AutopilotHarness = async (analysis, opts = {}) => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith(":status")) return { ...defaultRpc(a,p), protocolVersion: opts.status ?? 3 };
    if (a.endsWith("thread:state")) { await sleep(5); return { ...candidate(opts.seq ?? 10), protocolVersion: opts.thread ?? 3, sessionRevision: 7, authGeneration: 4, pendingL2: opts.pending ?? null, rounds: opts.rounds ?? 0 }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis, executionDraft: opts.executionDraft !== undefined ? opts.executionDraft : (analysis.execution_intent === "fill_missing_result" ? FILL_TEMPLATE : analysis.execution_intent === "request_existing_verification" ? "请补充运行与本次改动对应的既有验证并贴出真实结果。" : analysis.execution_intent === "recheck_public_acceptance" ? "请按本会话已公开的验收项逐条复核并贴出实测结论。" : null), revision: 3, sessionRevision: 8, rounds: opts.rounds ?? 1 };
    if (a.endsWith("ledger:list") && opts.ledger) await opts.ledger.promise;
    if (a.endsWith("session:apply")) return opts.apply ? opts.apply(p) : sessionAttempt(p);
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0, stop: 0 };
  const stopBtn = h.document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h);
  return { h, m, clicks, sendBtn };
};

test("M8 UI autopilot countdown shows bar+draft then auto-sends via 发送消息 only", async () => {
  const { h, m, clicks } = await m8AutopilotHarness(v3Execution);
  await sleep(200);
  includes(bubble(h).innerHTML, "3s 后自动发送给主 AI", "立即暂停", FILL_TEMPLATE);
  eq(clicks.send, 0); eq(clicks.stop, 0);
  await sleep(4000);
  eq(clicks.send, 1); eq(clicks.stop, 0);
  eq(m.calls.dispatch.at(-1).text, FILL_TEMPLATE);
  const [claim, report] = rpcCalls(h, "session:apply");
  deep([claim.op, claim.protocolVersion, claim.baseRevision, claim.authGeneration, claim.sourceSequence], ["claimL2Attempt",3,8,4,10]);
  eq(claim.draftDigest, require("node:crypto").createHash("sha256").update(FILL_TEMPLATE).digest("hex"));
  ok(claim.attemptId); deep([report.op,report.baseRevision,report.attemptId,report.state], ["reportL2Attempt",9,claim.attemptId,"confirmed"]);
  ok(h.toasts.some((t) => t.includes("已自动发送")));
  excludes(bubble(h).innerHTML, "后自动发送给主 AI");
});

test("M8 UI manual ■ 立即暂停 cancels countdown, keeps supervision, restores assist mode", async () => {
  const { h, m, clicks } = await m8AutopilotHarness(v3Execution);
  await sleep(200);
  includes(bubble(h).innerHTML, "立即暂停");
  bubbleAction(h, "autopilot-stop"); await sleep(80);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === false));
  includes(bubble(h).innerHTML, "已手动暂停托管");
  excludes(bubble(h).innerHTML, "立即暂停");
  excludes(bubble(h).innerHTML, "t3-comp-l2-bar");
  includes(pane(h).innerHTML, "L1 连续监工进行中");
  await sleep(3400);
  eq(clicks.send, 0); eq(clicks.stop, 0); eq(m.calls.dispatch.length, 0);
});

// ---- M8 R2: 8 blind-review counterexamples (must be red before the fix) ----

test("R2 P1-1 real ProseMirror text node (isText+isAtom+text) is not a composer atom; safeSend still sends", async () => {
  const h = await mounted(), hooks = h.hooks, document = h.document;
  const wrapDoc = (inner) => ({
    isAtom: false, type: { name: "doc" },
    content: { forEach(fn) { fn({ isAtom: false, type: { name: "paragraph" }, content: { forEach(f2) { if (inner) f2(inner, 0); } } }, 0); } },
  });
  const realText = { isText: true, isAtom: true, type: { name: "text" }, text: "继续补齐测试" };
  const seen = hooks.inspectDocEmpty(wrapDoc(realText));
  eq(seen.hasComposerAtom, false); eq(seen.text, "继续补齐测试"); eq(seen.docEmpty, false);
  eq(hooks.inspectDocEmpty(wrapDoc({ isAtom: true, type: { name: "image" }, content: { forEach() {} } })).hasComposerAtom, true);
  eq(hooks.inspectDocEmpty(wrapDoc({ isAtom: true, type: { name: "composer-mention" }, content: { forEach() {} } })).hasComposerAtom, true);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = wrapDoc({ isText: true, isAtom: true, type: { name: "text" }, text: tr._text }); };
  let clicks = 0;
  const sendBtn = document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks++; m.shell.appendChild(sendBtn);
  const res = await hooks.safeSendComposer("继续补齐测试", { document, editorElement: m.editorEl });
  eq(res.sent, true, JSON.stringify(res)); eq(res.filled, true); eq(clicks, 1); eq(m.calls.dispatch.length, 1);
});

test("R2 P1-2 scope switch before route event brakes countdown: no fill, no click (unit + UI)", async () => {
  const h = await mounted(), hooks = h.hooks;
  const m = h.mountComposer();
  let scopeVal = "local/t1", timerSeq = 0; const pending = new Map(); const sends = [];
  const ctrl = hooks.createAutopilotController({ permit: unitPermit,
    document: h.document, countdownSecs: 2, scopeKey: () => scopeVal,
    later: (fn) => { const id = ++timerSeq; pending.set(id, fn); return id; }, cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async (draft, opts) => { sends.push({ draft, aborted: opts?.shouldAbort?.() === true }); return { sent: true, filled: true }; },
  });
  const runTimers = () => { let g = 0; while (pending.size && g++ < 12) { const [id, fn] = pending.entries().next().value; pending.delete(id); fn(); } };
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent" };
  scopeVal = null;
  eq(ctrl.evaluateAndSchedule(base).scheduled, false); // null scope at start: brake, never schedule
  scopeVal = "local/t1";
  eq(ctrl.evaluateAndSchedule(base).scheduled, true);
  scopeVal = null; // switched away before any route event invalidated the epoch
  runTimers(); await sleep(10);
  eq(sends.length, 0); eq(ctrl.getState().active, false);
  ctrl.dispose();
  // UI: identical switch via pathname + routeKey, deliberately NOT firing route handlers.
  const u = await m8AutopilotHarness(v3Execution);
  await sleep(200); includes(bubble(u.h).innerHTML, "立即暂停");
  u.h.window.location.pathname = "/_t3_env_/remote-env/t2";
  u.h.ctx.routeKey = () => "/_t3_env_/remote-env/t2"; u.h.ctx.currentThreadId = () => "t2";
  await sleep(3400);
  eq(u.clicks.send, 0); eq(u.clicks.stop, 0); eq(u.m.calls.dispatch.length, 0);
});

test("R2 P1-3 closing supervise during mode save must not be overwritten by the slow config:set reply", async () => {
  const gate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith("config:set") && p.config?.supervision?.l2AutoSendExperimental === true) await gate.promise;
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 5, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(30);
  syntheticAction(h,"toggle-autopilot"); await sleep(30); // config:set now parked on the gate
  click(h, "supervise-stop"); await sleep(30); // user explicitly closes supervision meanwhile
  ok(rpcCalls(h, "supervise:stop").length >= 1);
  gate.resolve(); await sleep(80);
  eq(rpcCalls(h, "supervise:start").length, 0);
});

test("R2 P1-4 hardStop locks autopilot while the stop save is delayed; a fresh verdict cannot restart it", async () => {
  const h0 = await mounted(), hooks = h0.hooks;
  const m0 = h0.mountComposer();
  const ctrl = hooks.createAutopilotController({ permit: unitPermit,
    document: h0.document, countdownSecs: 2,
    fillOptions: () => ({ document: h0.document, editorElement: m0.editorEl }),
    safeSend: async () => ({ sent: true, filled: true }),
  });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent" };
  eq(typeof ctrl.hardStop, "function"); eq(typeof ctrl.clearHardStop, "function"); eq(typeof ctrl.isHardStopped, "function");
  ctrl.hardStop("已手动暂停托管，保留监工。");
  eq(ctrl.isHardStopped(), true); eq(ctrl.evaluateAndSchedule(base).scheduled, false);
  eq(ctrl.evaluateAndSchedule({ ...base, l2AutoSendExperimental: true }).scheduled, false);
  ctrl.clearHardStop(); eq(ctrl.isHardStopped(), false);
  eq(ctrl.evaluateAndSchedule(base).scheduled, true); ctrl.cancel();
  ctrl.hardStop("已手动暂停托管，保留监工。"); ctrl.reset(); eq(ctrl.isHardStopped(), false); ctrl.dispose();
  // UI: stop save parked on a gate; a second automatic verdict arrives before it lands.
  const gate = deferred(); let seqN = 10;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("config:set") && p.config?.supervision?.l2AutoSendExperimental === false) await gate.promise;
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: seqN++, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(250);
  includes(bubble(h).innerHTML, "3s 后自动发送给主 AI（第 2/5 轮）", "立即暂停", FILL_TEMPLATE);
  eq(rpcCalls(h, "session:apply").length, 0);
  bubbleAction(h, "autopilot-stop"); await sleep(50);
  click(h, "refresh"); await sleep(150); // fresh automatic verdict while config:set is still parked
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "is-autopilot");
  eq(clicks.send, 0); eq(m.calls.dispatch.length, 0);
  gate.resolve(); await sleep(50); h.instance.dispose();
});

test("R2 P1-5 automatic translate_question returning complete+draft under waiting_user never auto-sends", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state: "waiting_user", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "你选哪个方案？", refs: [], primary_action: { draft_prompt: "按方案 B 执行" } }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h); await sleep(200);
  const analyze = rpcCalls(h, "analyze").at(-1);
  eq(analyze?.mode, "translate_question"); eq(analyze?.automatic, true);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI");
  includes(bubble(h).innerHTML, "等你回答");
  eq(m.calls.dispatch.length, 0);
});

test("R2 P1-6 dismissing the bubble (先不管 ×) cancels the running autopilot countdown", async () => {
  const { h, m, clicks } = await m8AutopilotHarness(v3Execution);
  await sleep(200); includes(bubble(h).innerHTML, "立即暂停");
  bubbleAction(h, "dismiss"); await sleep(3400);
  eq(clicks.send, 0); eq(clicks.stop, 0); eq(m.calls.dispatch.length, 0);
});

test("R3 P1-1 dismiss after fill cancels the pending send before the button becomes ready", { timeout: 6000 }, async (t) => {
  const { h, m, clicks, sendBtn } = await m8AutopilotHarness(v3Execution);
  t.after(() => h.instance.dispose());
  sendBtn.disabled = true;
  const filled = deferred(), dispatch = m.view.dispatch;
  m.view.dispatch = (tr) => { dispatch(tr); filled.resolve(); };
  await filled.promise;
  eq(m.calls.dispatch[0].text, FILL_TEMPLATE);
  eq(clicks.send, 0);
  const ready = sleep(150).then(() => { sendBtn.disabled = false; });
  bubbleAction(h, "dismiss");
  await ready;
  await sleep(300);
  eq(clicks.send, 0); eq(clicks.stop, 0);
});

test("R3 P1-2 waiting_user refresh clears countdown without filling or sending while translation is pending", async (t) => {
  const { h, m, clicks } = await m8AutopilotHarness(v3Execution);
  const translation = deferred(), request = h.ctx.request;
  let translationStarted = false;
  t.after(() => { h.instance.dispose(); translation.resolve({}); });
  includes(bubble(h).innerHTML, "后自动发送给主 AI");
  h.ctx.request = (action, payload) => {
    if (action === "companion:thread:state") return { ...candidate(11, "waiting_user"), protocolVersion: 3, sessionRevision: 8, authGeneration: 4, supervisionLevel: "l2" };
    if (action === "companion:analyze" && payload.mode === "translate_question") { translationStarted = true; return translation.promise; }
    return request(action, payload);
  };
  click(h, "refresh"); await sleep(50);
  eq(translationStarted, true, "automatic translation is pending");
  excludes(bubble(h).innerHTML, "正在翻译 AI 的问题");
  await sleep(3300);
  eq(m.calls.dispatch.length, 0); eq(clicks.send, 0); eq(clicks.stop, 0);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI");
  excludes(microPill(h).textContent, "s 自动发");
});

test("R2 P1-7 split rm flags are high-risk; safeSend never clicks a button that only appears past the deadline", async () => {
  const h = await mounted(), hooks = h.hooks, document = h.document;
  for (const text of ["rm -r -f ./dist", "rm -f -r /tmp/x", "rm --recursive --force dir", "rm -rf dist", "rm -fr dist", "rm --no-preserve-root /"])
    ok(hooks.detectHighRiskDraft(text), "should block: " + text);
  for (const text of ["rm foo.tmp", "rm temp.txt", "请补齐并自测"]) eq(hooks.detectHighRiskDraft(text), null, "should allow: " + text);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  let clicks = 0;
  const sendBtn = document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.disabled = true; sendBtn.click = () => clicks++; m.shell.appendChild(sendBtn);
  let t = 0;
  const res = await hooks.safeSendComposer("请补齐并自测", {
    document, editorElement: m.editorEl, waitMs: 400, stepMs: 150,
    now: () => t, delay: async (ms) => { t += ms + 60; if (t >= 450) sendBtn.disabled = false; },
  });
  eq(res.sent, false, JSON.stringify(res)); eq(res.filled, true); eq(res.reason, "send_button_unavailable"); eq(clicks, 0);
});

test("R2 Item8 missing_items -> waiting_user -> missing_items does not count as two consecutive missing rounds", async () => {
  const h = await mounted(), hooks = h.hooks;
  const m = h.mountComposer();
  let escalates = 0, timerSeq = 0; const pending = new Map();
  const ctrl = hooks.createAutopilotController({ permit: unitPermit,
    document: h.document, countdownSecs: 2,
    later: (fn) => { const id = ++timerSeq; pending.set(id, fn); return id; }, cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async () => ({ sent: true, filled: true }), onStallEscalate: () => escalates++,
  });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, draft: "请补齐并自测", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent" };
  eq(ctrl.evaluateAndSchedule({ ...base, verdict: "missing_items" }).scheduled, true); ctrl.cancel();
  eq(ctrl.evaluateAndSchedule({ ...base, verdict: "waiting_user" }).scheduled, false);
  eq(ctrl.evaluateAndSchedule({ ...base, verdict: "missing_items" }).scheduled, true);
  eq(escalates, 0); ctrl.dispose();
});

// ---- Wave 2A: hybrid mascot ----
test("Wave2A: busy/verifying/running outrank stale complete verdict", async () => {
  const { hooks } = await mounted();
  eq(hooks.resolveMascotVisualState({ verdict: "complete", busy: true }), "checking");
  eq(hooks.resolveMascotVisualState({ verdict: "complete", syncState: "verifying" }), "verifying");
  eq(hooks.resolveMascotVisualState({ verdict: "complete", syncState: "running" }), "running");
  eq(hooks.resolveMascotVisualState({ verdict: "complete" }), "complete");
  eq(hooks.resolveMascotVisualState({ verdict: "missing_items", busy: true }), "checking");
  eq(hooks.resolveMascotVisualState({ verdict: "waiting_user" }), "waiting_user");
});
test("Wave2A: hybrid border geometry, typing/poke/peekaboo states", async () => {
  const h = await mounted(), { document } = h;
  const { editorEl } = h.mountComposer();
  const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(30); };
  await fireVisible();
  const host = document.getElementById("t3-comp-mascot-host"); ok(host); eq(host.hidden, false);
  ok(host.classList.contains("t3-comp-skin-muse-3d"));
  eq(host.style.left, "848px"); eq(host.style.top, "468px");
  const hybrid = host.querySelector(".t3-comp-hybrid"); ok(hybrid);
  eq(hybrid.dataset.hybridState, "idle");
  includes(host.innerHTML, "t3-comp-hybrid-face-svg", "t3-comp-perch-shadow", "t3-comp-upper-stage", "t3-comp-fg-paw");
  editorEl.value = "hello"; editorEl.dispatch("input", { target: editorEl }); await sleep(10);
  eq(hybrid.dataset.hybridState, "typing");
  const btn = host.querySelector(".t3-comp-mascot-btn"); ok(btn);
  btn.dispatch("click", { target: btn }); await sleep(10);
  eq(hybrid.dataset.hybridState, "poke");
  btn.dispatch("click", { target: btn }); btn.dispatch("click", { target: btn }); await sleep(10);
  eq(hybrid.dataset.hybridState, "peekaboo");
});
test("Wave2A: claude-pixel skin zero-regression geometry and hybrid CSS contract", async () => {
  const h = await mounted(), { document } = h, css = h.styles.join("\n");
  const museRule = css.match(/\.t3-comp-skin-muse-3d\{([^}]*)\}/)?.[1] ?? "";
  includes(museRule, "width:40px", "height:37px");
  const stageRule = css.match(/\.t3-comp-upper-stage\{([^}]*)\}/)?.[1] ?? "";
  includes(stageRule, "height:64px", "overflow:hidden");
  const shadowRule = css.match(/\.t3-comp-perch-shadow\{([^}]*)\}/)?.[1] ?? "";
  includes(shadowRule, "top:61px");
  includes(css, "prefers-reduced-motion: reduce", ".t3-comp-motion-off .t3-comp-hybrid");
  excludes(css, "fx-spark", "spark-pop");
  h.mountComposer();
  const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(30); };
  await fireVisible();
  change(h, "Skin", "claude-pixel"); await sleep(50); await fireVisible();
  const host = document.getElementById("t3-comp-mascot-host"); ok(host);
  ok(host.classList.contains("t3-comp-skin-claude"));
  eq(host.style.left, "834px"); eq(host.style.top, "448px");
  const btn = host.querySelector(".t3-comp-mascot-btn"); ok(btn);
  includes(btn.innerHTML, "t3-comp-claude-svg");
  excludes(btn.innerHTML, "t3-comp-hybrid", "<span");
  const hybridSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/muse-hybrid.ts"), "utf8");
  includes(hybridSrc, "passive: true", "translate3d(", "45000", "3200", "2400");
  eq((hybridSrc.match(/\.innerHTML =/g) || []).length, 1);
  const anchorSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/mascot-anchor.ts"), "utf8");
  includes(anchorSrc, "rect.right - 52", "rect.top - 32", "rect.right - 66", "rect.top - 52");
  includes(uiSource, "data:image/webp");
});

// ---- Wave 2A R2: skin-switch detach + document.hidden cancel-all (red before the fix) ----
function trackTimerIds() {
  const realSet = globalThis.setTimeout, realClear = globalThis.clearTimeout;
  const pending = new Map(); let seq = 0;
  globalThis.setTimeout = (fn, ms, ...args) => {
    const id = ++seq;
    const t = realSet(() => { pending.delete(id); fn(...args); }, ms);
    pending.set(id, { t, ms });
    return t;
  };
  globalThis.clearTimeout = (t) => {
    for (const [id, e] of pending) if (e.t === t) pending.delete(id);
    return realClear(t);
  };
  return { pending, restore() { globalThis.setTimeout = realSet; globalThis.clearTimeout = realClear; } };
}
function trackDocument(doc) {
  const reg = new Map();
  doc.hidden = false;
  doc.addEventListener = (ev, cb) => { if (!reg.has(ev)) reg.set(ev, new Set()); reg.get(ev).add(cb); };
  doc.removeEventListener = (ev, cb) => { reg.get(ev)?.delete(cb); };
  return {
    count: (ev) => reg.get(ev)?.size || 0,
    fire: (ev, e = {}) => { for (const cb of [...(reg.get(ev) || [])]) cb(e); },
  };
}
const listenerCount = (el, ev) => el?._listeners?.get(ev)?.size || 0;

test("Wave2A R2: muse-3d -> claude-pixel detaches input/pointermove/visibilitychange and clears typing/poke/gaze timers; claude-pixel input stays silent; back-switch resumes clean idle", async () => {
  const timers = trackTimerIds();
  let h;
  try {
    h = createHarness();
    const { document } = h, docTrack = trackDocument(document);
    const { editorEl } = h.mountComposer();
    h.instance = await mountPlugin(h);
    const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(30); };
    await fireVisible();
    const host = document.getElementById("t3-comp-mascot-host"); ok(host); eq(host.hidden, false);
    const hybridEl = () => host.querySelector(".t3-comp-hybrid");
    const hybridBefore = hybridEl(); ok(hybridBefore);
    eq(listenerCount(editorEl, "input"), 1); eq((h.winListeners.pointermove || []).length, 1); eq(docTrack.count("visibilitychange"), 2);
    const newByDelay = (before, delays) => [...timers.pending.entries()]
      .filter(([id, e]) => !before.has(id) && delays.includes(e.ms)).map(([id]) => id);
    let before = new Set(timers.pending.keys());
    editorEl.value = "hello"; editorEl.dispatch("input", { target: editorEl });
    eq(hybridBefore.dataset.hybridState, "typing");
    const typingIds = newByDelay(before, [2400]); ok(typingIds.length >= 1, "typing 2400ms timer scheduled");
    before = new Set(timers.pending.keys());
    for (const fn of [...(h.winListeners.pointermove || [])]) fn({ clientX: 260, clientY: 125 });
    const gazeIds = newByDelay(before, [0, 1]); ok(gazeIds.length >= 1, "gaze rAF scheduled");
    before = new Set(timers.pending.keys());
    const btn = host.querySelector(".t3-comp-mascot-btn"); ok(btn);
    btn.dispatch("click", { target: btn });
    eq(hybridBefore.dataset.hybridState, "poke");
    const pokeIds = newByDelay(before, [1100, 1800]); ok(pokeIds.length >= 1, "poke timer scheduled");
    await change(h, "Skin", "claude-pixel"); await sleep(30); // flush the void-fired saveSettings -> syncMascot -> setSkin chain
    eq(listenerCount(editorEl, "input"), 0, "input listener detached on skin switch");
    eq((h.winListeners.pointermove || []).length, 0, "pointermove listener detached on skin switch");
    eq(docTrack.count("visibilitychange"), 1, "muse-hybrid visibilitychange listener detached on skin switch (lifecycle listener remains)");
    for (const id of [...typingIds, ...gazeIds, ...pokeIds]) eq(timers.pending.has(id), false, "hybrid timer/rAF cleared on suspend");
    eq(hybridBefore.dataset.hybridState, "idle", "transient poke/typing overlay cleared on suspend");
    ok(host.classList.contains("t3-comp-skin-claude"));
    // position()/refresh equivalent + input while claude-pixel: silent, no typing, no fresh 2400ms timer.
    const snap = new Set(timers.pending.keys());
    editorEl.value = "still typing"; editorEl.dispatch("input", { target: editorEl });
    await fireVisible();
    eq(hybridBefore.dataset.hybridState, "idle");
    eq(newByDelay(snap, [2400]).length, 0, "no typing timer created while claude-pixel");
    eq(listenerCount(editorEl, "input"), 0); eq(docTrack.count("visibilitychange"), 1);
    // Back to muse-3d: clean idle, listeners rebind, typing responds again.
    await change(h, "Skin", "muse-3d"); await fireVisible();
    const hybrid2 = hybridEl(); ok(hybrid2);
    eq(hybrid2.dataset.hybridState, "idle", "clean idle after back-switch (no stale poke/typing)");
    eq(listenerCount(editorEl, "input"), 1); eq((h.winListeners.pointermove || []).length, 1); eq(docTrack.count("visibilitychange"), 2);
    editorEl.value = "again"; editorEl.dispatch("input", { target: editorEl }); await sleep(10);
    eq(hybrid2.dataset.hybridState, "typing");
    h.instance.dispose();
    eq(docTrack.count("visibilitychange"), 0, "all visibilitychange listeners detached on dispose");
  } finally {
    try { h?.instance?.dispose(); } catch { /* detached roots may already be gone */ }
    timers.restore();
  }
});

test("Wave2A R2: document.hidden clears every hybrid timer+rAF synchronously; visible again resumes", async () => {
  const timers = trackTimerIds();
  let h, document;
  try {
    h = createHarness(); document = h.document;
    const docTrack = trackDocument(document);
    const { editorEl } = h.mountComposer();
    h.instance = await mountPlugin(h);
    const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(30); };
    await fireVisible();
    const host = document.getElementById("t3-comp-mascot-host"); ok(host);
    const hybridEl = host.querySelector(".t3-comp-hybrid"); ok(hybridEl);
    const newByDelay = (before, delays) => [...timers.pending.entries()]
      .filter(([id, e]) => !before.has(id) && delays.includes(e.ms)).map(([id]) => id);
    let before = new Set(timers.pending.keys());
    editorEl.value = "hello"; editorEl.dispatch("input", { target: editorEl });
    eq(hybridEl.dataset.hybridState, "typing");
    const typingIds = newByDelay(before, [2400]); ok(typingIds.length >= 1);
    before = new Set(timers.pending.keys());
    for (const fn of [...(h.winListeners.pointermove || [])]) fn({ clientX: 260, clientY: 125 });
    const gazeIds = newByDelay(before, [0, 1]); ok(gazeIds.length >= 1, "gaze rAF scheduled");
    before = new Set(timers.pending.keys());
    const btn = host.querySelector(".t3-comp-mascot-btn"); btn.dispatch("click", { target: btn });
    eq(hybridEl.dataset.hybridState, "poke");
    const pokeIds = newByDelay(before, [1100, 1800]); ok(pokeIds.length >= 1);
    document.hidden = true; docTrack.fire("visibilitychange");
    for (const id of [...typingIds, ...gazeIds, ...pokeIds]) eq(timers.pending.has(id), false, "timer/rAF cleared on document.hidden");
    eq(hybridEl.dataset.hybridState, "idle", "transient overlay cleared on document.hidden");
    document.hidden = false; docTrack.fire("visibilitychange"); await sleep(10);
    editorEl.value = "back"; editorEl.dispatch("input", { target: editorEl }); await sleep(10);
    eq(hybridEl.dataset.hybridState, "typing", "typing resumes after visible again");
  } finally {
    try { if (document) document.hidden = false; h?.instance?.dispose(); } catch { /* ignore */ }
    timers.restore();
  }
});

test("Wave2A R2 NOTE: claude-pixel poke rAF is cancelled when switching back to muse-3d", async () => {
  const h = await mounted(), { document } = h;
  const { editorEl } = h.mountComposer(); void editorEl;
  const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(30); };
  await fireVisible();
  await change(h, "Skin", "claude-pixel"); await fireVisible();
  const host = document.getElementById("t3-comp-mascot-host"); ok(host);
  const btn = host.querySelector(".t3-comp-mascot-btn"); ok(btn);
  btn.dispatch("click", { target: btn }); // schedules poke rAF (macrotask)
  await change(h, "Skin", "muse-3d"); await sleep(30);
  eq(host.classList.contains("t3-comp-poke"), false, "stale claude poke class must not land after back-switch");
});

// ---- Wave 2B: ghost suggest, minimal auto, auto-supervise, minimal bubble, autopilot decisionKind, micro pill ----

test("Wave2B ghost: Tab fills full text, Esc/printable/composition dismiss, dismissed sequence no-reshow, non-empty blocked, placeholder restored", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const { editorEl, shell } = m;
  editorEl.setAttribute("placeholder", "输入消息…");
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document,
    window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  eq(typeof ctrl.show, "function");
  eq(ctrl.show("  下一步\n补齐自测  ", { sequence: 7 }), true);
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost);
  includes(ghost.textContent, "下一步\n补齐自测", "⇥ Tab");
  eq(editorEl.getAttribute("placeholder"), null);
  let prevented = false;
  editorEl.dispatch("keydown", { key: "Tab", target: editorEl, preventDefault() { prevented = true; }, stopImmediatePropagation() {} });
  eq(prevented, true);
  deep(fills, ["下一步\n补齐自测"]);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  eq(editorEl.getAttribute("placeholder"), "输入消息…");
  eq(ctrl.show("再推进一步", { sequence: 7 }), true, "Tab suspends (retains candidate), it must not dismiss the sequence");
  eq(ctrl.show("再推进一步", { sequence: 8 }), true);
  editorEl.dispatch("keydown", { key: "Escape", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  ok(!h.document.getElementById("t3-hud-prompt-ghost"));
  eq(ctrl.show("第三步", { sequence: 9 }), true);
  editorEl.dispatch("keydown", { key: "a", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  ok(!h.document.getElementById("t3-hud-prompt-ghost"));
  eq(ctrl.show("第四步", { sequence: 10 }), true);
  editorEl.dispatch("compositionstart", { target: editorEl });
  ok(!h.document.getElementById("t3-hud-prompt-ghost"));
  ctrl.dispose();
  shell.remove();
  const m2 = h.mountComposer({ editorOpts: { text: "已有字" } });
  const ctrl2 = h.hooks.createGhostSuggestController({
    document: h.document,
    window: h.window,
    safeFill: () => ({ filled: true }),
  });
  eq(ctrl2.show("不应显示"), false);
  ok(!h.document.getElementById("t3-hud-prompt-ghost"));
  ctrl2.dispose();
  m2.shell.remove();
});

test("Wave2B minimal auto: stale history zero auto analyze; fresh persisted candidate shows a silent ghost; ready_to_close silent", async () => {
  const runCase = async (final, lastMs) => {
    const h = createHarness({
      rpcHandler: async (a, p) => {
        if (a.endsWith("thread:state")) {
          return {
            protocolVersion: 3, supervising: true,
            sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 },
            analyzedThrough: 5,
            revision: 3,
            rounds: 0,
            muted: false,
            ctoMode: "milestone",
            lastMessageAtMs: lastMs, tabSuggestion: final.primary_action && Date.now() - lastMs < 120000 ? { sequence: 10, text: final.primary_action.draft_prompt } : null,
          };
        }
        if (a.endsWith(":analyze")) return { ok: true, analysis: final, revision: 3, rounds: 1 };
        return defaultRpc(a, p);
      },
    });
    const m = h.mountComposer();
    h.instance = await mountPlugin(h);
    await sleep(80);
    return { h, m };
  };
  const proposeFinal = {
    type: "Final",
    verdict: "complete",
    decision_kind: "propose_next_scope",
    text: "下一步建议",
    refs: [],
    primary_action: { draft_prompt: "请继续完成下一步" },
  };
  const stale = await runCase(proposeFinal, Date.now() - 3600_000);
  eq(rpcCalls(stale.h, "analyze").filter((p) => p.automatic).length, 0);
  await sleep(30);
  eq(rpcCalls(stale.h, "analyze").filter((p) => p.automatic).length, 0);
  stale.h.instance.dispose();
  stale.m.shell.remove();

  const fresh = await runCase(proposeFinal, Date.now() - 60_000);
  const autoFresh = rpcCalls(fresh.h, "analyze").filter((p) => p.automatic);
  eq(autoFresh.length, 0); eq(rpcCalls(fresh.h, "tab:predict").length, 0);
  eq(bubble(fresh.h).innerHTML, "");
  const ghost = fresh.h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost);
  includes(ghost.textContent, "请继续完成下一步", "⇥ Tab");
  eq(microPill(fresh.h).hidden, true);
  fresh.h.instance.dispose();
  fresh.m.shell.remove();

  const readyFinal = {
    type: "Final",
    verdict: "complete",
    decision_kind: "ready_to_close",
    text: "都完成了",
    refs: [],
    primary_action: null,
  };
  const ready = await runCase(readyFinal, Date.now() - 60_000);
  const autoReady = rpcCalls(ready.h, "analyze").filter((p) => p.automatic);
  eq(autoReady.length, 0); eq(rpcCalls(ready.h, "tab:predict").length, 0);
  eq(bubble(ready.h).innerHTML, "");
  eq(ready.h.document.getElementById("t3-hud-prompt-ghost"), null);
  ok(!ready.h.toasts.some((t) => t.includes("托管自动结束")));
  ready.h.instance.dispose();
  ready.m.shell.remove();
});

test("Wave2B auto-supervise: local load starts once, refresh dedupes, manual stop sticks, muted never starts", async () => {
  let starts = 0;
  const h = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) { starts++; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  });
  await sleep(40);
  eq(starts, 1);
  click(h, "refresh");
  await sleep(40);
  eq(starts, 1);
  click(h, "supervise-stop");
  await sleep(30);
  click(h, "refresh");
  await sleep(40);
  eq(starts, 1);

  let starts2 = 0;
  const h2 = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) { starts2++; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: true };
    return defaultRpc(a, p);
  });
  await sleep(40);
  eq(starts2, 0);
  void h2;
});

test("Wave2B minimal bubble: 36px topbar, memory book 3 layers, strategy setMode RPC, director ask", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) return strategyFixture()(a,p);
    if (a.endsWith("strategy:apply")) return { ok: true, revision: 3, mode: p.mode, items: [], preferences: {}, ephemeral: false };
    return defaultRpc(a, p);
  });
  h.mountComposer();
  openBubble(h);
  await sleep();
  includes(
    bubble(h).innerHTML,
    "t3-comp-topbar",
    'data-page="chat"',
    'data-page="arch"',
    'data-page="memory"',
    'data-page="loop"',
    'data-page="settings"',
    'data-bubble-action="close"',
    "随时侧聊探讨，不会发给主会话…",
    'data-bubble-action="bubble-ask"',
  );
  excludes(bubble(h).innerHTML, "看现在进度", "验收这一轮", "预测下一步", "翻译 AI 提问", "请外援梳理", "帮我说清楚", "问小助手");
  bubbleAction(h, "view-steward");
  await sleep();
  includes(bubble(h).innerHTML, "🔒 小人独立记忆 · 主会话默认 0 可见", "第 1 层 · 项目战略卡", "第 2 层 · 当前会话工作态", "第 3 层 · 监工观察", "千万别动老数据", "导出按钮还没测通"); excludes(bubble(h).innerHTML, "steward-pin-claim", "一键全部钉进项目", "本会话已自动记下");
  navPage(h, "settings");
  await sleep();
  const activeModeBtn = bubble(h).querySelectorAll('[data-bubble-action="strategy-mode-set"]').find(el => el.getAttribute("data-mode") === "active");
  ok(activeModeBtn, "inline settings exposes strategy-mode-set active");
  bubble(h).dispatch("click", { target: activeModeBtn });
  await sleep();
  const sm = rpcCalls(h, "strategy:apply").at(-1);
  ok(sm);
  eq(sm.op, "setMode");
  eq(sm.mode, "active");
  eq(sm.baseRevision, 2);
  eq(rpcCalls(h, "brief:setMode").length, 0, "retired brief:setMode must never be called");
  navPage(h, "chat");
  await sleep();
  const el = setBubbleInput(h, "我现在该干嘛");
  submitBubble(h, el);
  await sleep();
  const call = rpcCalls(h, "analyze").at(-1);
  eq(call.mode, "director");
  eq(call.automatic, false);
  eq(call.text, "我现在该干嘛");
  eq(Object.hasOwn(call, "history"), false);
});

test("Wave2B autopilot decisionKind: propose schedules, ready stops, ask_decision pauses, high-risk brakes; UI ready_to_close toasts and never sends", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const ctrl = h.hooks.createAutopilotController({ permit: unitPermit, document: h.document, countdownSecs: 3 });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "complete", draft: "请继续下一步", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent" };
  let r = ctrl.evaluateAndSchedule({ ...base, decisionKind: "propose_next_scope" });
  eq(r.scheduled, true);
  ctrl.cancel();
  r = ctrl.evaluateAndSchedule({ ...base, decisionKind: "ready_to_close" });
  eq(r.scheduled, false);
  includes(ctrl.getState().pausedReason, "已全部完成");
  r = ctrl.evaluateAndSchedule({ ...base, decisionKind: "ask_decision" });
  eq(r.scheduled, false);
  includes(ctrl.getState().pausedReason, "拍板");
  r = ctrl.evaluateAndSchedule({ ...base, verdict: "missing_items", decisionKind: "fix_gap", draft: "rm -rf /tmp/x" });
  eq(r.scheduled, false);
  includes(ctrl.getState().pausedReason, "高风险");
  ctrl.dispose();
  m.shell.remove();

  const { h: hh, m: mm, clicks } = await m8AutopilotHarness({
    type: "Final",
    verdict: "complete",
    decision_kind: "ready_to_close",
    text: "都完成了",
    refs: [],
    primary_action: null,
  });
  await sleep(300);
  ok(hh.toasts.some((t) => t.includes("用户需求已全部完成，托管自动结束")));
  eq(clicks.send, 0);
  eq(mm.calls.dispatch.length, 0);
  hh.instance.dispose();
  mm.shell.remove();
});

test("Wave2B micro pill minimal symbols", async () => {
  const { hooks } = await mounted();
  const base = { busyOp: null, verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 0, autopilotEnabled: false };
  eq(hooks.deriveMicroPill({ ...base, busyOp: "advisor" }), null);
  eq(hooks.deriveMicroPill({ ...base, busyOp: "analyze" }), null);
  eq(hooks.deriveMicroPill({ ...base, verdict: "complete" }), null);
  eq(hooks.deriveMicroPill({ ...base, decisionKind: "ready_to_close" }), null);
  eq(hooks.deriveMicroPill({ ...base, decisionKind: "propose_next_scope" }), null);
  eq(hooks.deriveMicroPill({ ...base, verdict: "missing_items" }).text, "!");
  eq(hooks.deriveMicroPill({ ...base, decisionKind: "fix_gap" }).text, "!");
  eq(hooks.deriveMicroPill({ ...base, verdict: "insufficient_evidence" }).text, "!");
  eq(hooks.deriveMicroPill({ ...base, verdict: "waiting_user" }), null);
  eq(hooks.deriveMicroPill({ ...base, decisionKind: "ask_decision" }), null);
  eq(hooks.deriveMicroPill({ ...base, autopilotSecs: 3 }).text, "⚡ 3s");
  eq(hooks.deriveMicroPill(base), null);
  eq(hooks.humanizeAdvisorTrigger("consecutive_missing", (zh) => zh), "连续遗漏，已借脑诊断");
  eq(hooks.humanizeAdvisorTrigger("large_diff_drift", (zh) => zh), "改动偏大，已借脑防偏航");
});

// ---- Wave 2B R2 (Astra R1 P1-1..P1-6 + NOTE1..3): red before the fix ----
const missingFinalR2 = { type: "Final", schema_version: 3, verdict: "missing_items", text: "请补齐并自测", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null };

test("Wave2B R2 P1-1: closing bubble via toggle or Enter Ask cancels autopilot countdown", async () => {
  const a = await m8AutopilotHarness(missingFinalR2);
  await sleep(250); includes(bubble(a.h).innerHTML, "立即暂停");
  openBubble(a.h); await sleep(3400);
  eq(a.clicks.send, 0); eq(a.m.calls.dispatch.length, 0);
  a.h.instance.dispose(); a.m.shell.remove();
  const b = await m8AutopilotHarness(missingFinalR2);
  await sleep(250); includes(bubble(b.h).innerHTML, "立即暂停");
  const el = setBubbleInput(b.h, "我在问一句");
  submitBubble(b.h, el); await sleep(3400);
  eq(b.clicks.send, 0); eq(b.m.calls.dispatch.length, 0);
  b.h.instance.dispose(); b.m.shell.remove();
});

test("Wave2B R2 P1-2: manual supervise stop sticks across thread switch; autopilot never inherited", async () => {
  let starts = 0, stops = 0;
  const h = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) { starts++; return { ok: true, supervising: true }; }
    if (a.endsWith("supervise:stop")) { stops++; return { ok: true, supervising: false }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  });
  await sleep(60); eq(starts, 1);
  click(h, "supervise-stop"); await sleep(40); ok(stops >= 1);
  local(h, "t2"); await sleep(100); eq(starts, 2);
  local(h, "t1"); await sleep(100); eq(starts, 2);
  h.instance.dispose();

  const mk = () => createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const hh = mk(); const mm = hh.mountComposer();
  mm.view.dispatch = (tr) => { mm.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); mm.view.state.doc = makeDoc(tr._text, false); };
  const clicks2 = { send: 0 };
  const sendBtn2 = hh.document.createElement("button"); sendBtn2.setAttribute("aria-label", "发送消息"); sendBtn2.click = () => clicks2.send++; mm.shell.appendChild(sendBtn2);
  hh.instance = await mountPlugin(hh); await sleep(250);
  includes(bubble(hh).innerHTML, "立即暂停");
  local(hh, "t2"); await sleep(400);
  deep(rpcCalls(hh, "analyze").filter(p => p.automatic).map(p => p.threadId), ["t1"], "a switched thread cannot inherit L2 or trigger L1");
  excludes(bubble(hh).innerHTML, "立即暂停", "后自动发送给主 AI");
  eq(clicks2.send, 0); eq(mm.calls.dispatch.length, 0);
  hh.instance.dispose(); mm.shell.remove();
});

test("Wave2B R2 P1-3: complete+empty draft under propose_next_scope hard-stops and disarms autopilot", async () => {
  let seq = 10, step = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a.endsWith(":analyze")) { step++; return step === 1
      ? { ok: true, analysis: { type: "Final", verdict: "complete", decision_kind: "propose_next_scope", text: "都完成了", refs: [], primary_action: null }, revision: 3, rounds: 1 }
      : { ok: true, analysis: missingFinalR2, revision: 3, rounds: 2 }; }
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(300);
  ok(h.toasts.some((t) => t.includes("用户需求已全部完成，托管自动结束")));
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === false));
  seq = 11; click(h, "refresh"); await sleep(300);
  excludes(bubble(h).innerHTML, "立即暂停", "后自动发送给主 AI");
  eq(clicks.send, 0); eq(m.calls.dispatch.length, 0);
  h.instance.dispose(); m.shell.remove();
});

test("Wave2B R2 P1-4: changed=0 sequence advance and cross-thread running edge never auto-analyze stale history", async () => {
  let seq = 10, changed = 0;
  const staleMs = Date.now() - 3600_000;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: seq, state: "candidate_done", changed, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: staleMs };
    if (a.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h); await sleep(150);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0);
  seq = 11; changed = 0; click(h, "refresh"); await sleep(200);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0);
  h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning: true } }); await sleep(20);
  local(h, "t2"); await sleep(150);
  h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning: false } }); await sleep(20);
  click(h, "refresh"); await sleep(200);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0);
  h.instance.dispose(); m.shell.remove();
});

test("Wave2B R2 P1-5: auto-supervise start, idle same-sequence, and advisor round never request foreground prediction", async () => {
  const a = createHarness({ rpcHandler: async (x, p) => {
    if (x.endsWith("supervise:start")) return { ok: true, supervising: true };
    if (x.endsWith("thread:state")) return { supervising: false, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (x.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(x, p);
  } });
  const am = a.mountComposer(); a.instance = await mountPlugin(a); await sleep(250);
  eq(rpcCalls(a, "analyze").filter((p) => p.automatic).length, 0);
  a.instance.dispose(); am.shell.remove();

  const mkIdle = (withHint) => createHarness({ rpcHandler: async (x, p) => {
    if (x.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000,
      advisorHint: withHint ? { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 } : null };
    if (x.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(x, p);
  } });
  const b = mkIdle(false); const bm = b.mountComposer(); b.instance = await mountPlugin(b); await sleep(250);
  const ba = rpcCalls(b, "analyze").filter((p) => p.automatic);
  eq(ba.length, 0); eq(rpcCalls(b, "tab:predict").length, 0);
  b.instance.dispose(); bm.shell.remove();

  const c = mkIdle(true); const cm = c.mountComposer(); c.instance = await mountPlugin(c); await sleep(300);
  eq(rpcCalls(c, "advisor:run").filter((p) => p.automatic).length, 0, "retired radar hint must never auto-fire advisor");
  const ca = rpcCalls(c, "analyze").filter((p) => p.automatic);
  eq(ca.length, 0); eq(rpcCalls(c, "tab:predict").length, 0);
  c.instance.dispose(); cm.shell.remove();
});

test("Wave2B R2 P1-6: auto-started supervision is stopped on thread switch but kept across dispose (hot reload)", async () => {
  const mkAuto = () => createHarness({ rpcHandler: async (x, p) => {
    if (x.endsWith("supervise:start")) return { ok: true, supervising: true };
    if (x.endsWith("supervise:stop")) return { ok: true, supervising: false };
    if (x.endsWith("thread:state")) return { ...defaultRpc(x, p), supervising: false, muted: false };
    return defaultRpc(x, p);
  } });
  const h = mkAuto(); const m = h.mountComposer(); h.instance = await mountPlugin(h); await sleep(80);
  ok(rpcCalls(h, "supervise:start").some((p) => p.threadId === "t1"));
  local(h, "t2"); await sleep(150);
  ok(rpcCalls(h, "supervise:stop").some((p) => p.threadId === "t1"));
  h.instance.dispose(); m.shell.remove();

  const h2 = mkAuto(); const m2 = h2.mountComposer(); h2.instance = await mountPlugin(h2); await sleep(80);
  ok(rpcCalls(h2, "supervise:start").some((p) => p.threadId === "t1"));
  h2.instance.dispose(); await sleep(50);
  eq(rpcCalls(h2, "supervise:stop").filter((p) => p.threadId === "t1").length, 0, "dispose must never stop backend supervision (hot reload keeps L1 armed)");
  m2.shell.remove();
});

test("Wave2B R2 NOTE: ghost source clean types, Tab yields to late native suggestion, automatic advisor failure silent", async () => {
  const src = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/ghost-suggest.ts"), "utf8");
  excludes(src, "as unknown as", "as any", "@ts-ignore");
  const h = await mounted();
  const m = h.mountComposer();
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({ document: h.document, window: h.window, safeFill: (t) => { fills.push(t); return { filled: true }; } });
  eq(ctrl.show("下一步补齐", { sequence: 1 }), true);
  const native = h.document.createElement("div"); native.setAttribute("data-testid", "prompt-suggestion"); native.textContent = "原生建议"; m.shell.appendChild(native);
  let prevented = false;
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() { prevented = true; }, stopImmediatePropagation() {} });
  eq(prevented, false); deep(fills, []); eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  ctrl.dispose(); m.shell.remove();

  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const h2 = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, advisorHint: hint, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 5 };
    if (a.endsWith("advisor:run")) return { ok: false, code: "COMPANION_UNAVAILABLE", error: "boom" };
    return defaultRpc(a, p);
  });
  h2.mountComposer(); openBubble(h2); await sleep(250);
  eq(rpcCalls(h2, "advisor:run").filter((p) => p.automatic).length, 0, "retired radar must not fire (failure-silence case is now vacuous)");
  excludes(bubble(h2).innerHTML, 'role="alert"', "小助手暂时连不上");
  h2.instance.dispose();
});

test("Wave2B R3 P1-6: switch and dispose queue cleanup behind each in-flight auto-start", async t => {
  const first = deferred(), second = deferred(), trace = [];
  const h = await mounted(async (action, p) => {
    if (action.endsWith("supervise:start")) {
      trace.push("start:" + p.threadId);
      await (p.threadId === "t1" ? first : second).promise;
    }
    if (action.endsWith("supervise:stop")) trace.push("stop:" + p.threadId);
    return defaultRpc(action, p);
  });
  t.after(() => { first.resolve(); second.resolve(); h.instance.dispose(); });
  deep(trace, ["start:t1"]);
  local(h, "t2"); await flushRpc();
  const beforeReply = [...trace];
  first.resolve(); await flushRpc();
  h.instance.dispose(); await flushRpc();
  const beforeDisposeReply = [...trace];
  second.resolve(); await flushRpc();
  deep(trace, ["start:t1", "stop:t1", "start:t2"], "dispose must not stop the t2 slot (hot reload keeps supervision)");
  deep(beforeReply, ["start:t1"]);
  deep(beforeDisposeReply, trace);
  deep(rpcCalls(h, "supervise:stop"), rpcCalls(h, "supervise:start").slice(0, 1), "switch stop payload must exactly match the pre-switch auto-start payload");
});

test("Wave2B R3 P1-6: 65 local switches and repeated remote detours never overlap auto slots", async t => {
  const active = new Set();
  let peak = 0;
  const h = await mounted(async (action, p) => {
    if (action.endsWith("supervise:start")) {
      active.add(p.threadId);
      peak = Math.max(peak, active.size);
    }
    if (action.endsWith("supervise:stop")) {
      await flushRpc(); // A new scope must wait for the old server slot to be released.
      active.delete(p.threadId);
    }
    if (action.endsWith("thread:state")) return { ...defaultRpc(action, p), supervising: active.has(p.threadId) };
    return defaultRpc(action, p);
  });
  t.after(() => h.instance.dispose());
  for (let i = 2; i <= 76; i++) {
    if (i > 66) {
      const mark = h.calls.length;
      switchContext(h, remote); await flushRpc();
      switchContext(h, null); await flushRpc();
      eq(scopedCallsAfter(h, mark).length, 0);
    }
    local(h, "t" + i); await flushRpc(); await flushRpc();
    deep([...active], ["t" + i]);
  }
  h.instance.dispose(); await flushRpc(); await flushRpc();
  eq(active.size, 1, "last auto slot stays armed across dispose (hot reload); switch stops above still release every prior slot");
  eq(peak, 1);
});

test("Wave2B R3 P1-6: rejected or declined auto-start leaves no cleanup for dispose", async () => {
  for (const response of [{ ok: false, code: "COMPANION_UNAVAILABLE" }, { ok: true, supervising: false }]) {
    const h = await mounted((a, p) => a.endsWith("supervise:start") ? response : defaultRpc(a, p));
    h.instance.dispose(); await flushRpc();
    eq(rpcCalls(h, "supervise:start").length, 1);
    eq(rpcCalls(h, "supervise:stop").length, 0);
  }
});

test("Wave2B R3 P1-6: same thread ID in another worktree releases the original slot", async () => {
  const h = await mounted();
  switchContext(h, { threadId: "t1", environmentId: "local", worktreeId: "w2", projectRoot: "/tmp/w2" });
  await flushRpc();
  h.instance.dispose(); await flushRpc();
  deep(rpcCalls(h, "supervise:stop").map(p => p.projectRoot), ["/tmp/proj"], "only the worktree-switch stop fires; dispose keeps the w2 slot armed");
});

test("Wave2B R3 P1-6: switching before a queued manual stop runs still cleans up the auto slot", async () => {
  const start = deferred();
  const h = await mounted((a, p) => a.endsWith("supervise:start") ? start.promise : defaultRpc(a, p));
  click(h, "supervise-stop");
  local(h, "t2");
  start.resolve({ ok: true, supervising: true }); await flushRpc();
  h.instance.dispose(); await flushRpc();
  deep(rpcCalls(h, "supervise:stop").map(p => p.threadId), ["t1"], "manual/switch stop for t1 fires once; dispose adds no t2 stop");
});

test("Wave4B: default max effort, 3 backends (muse-code/codex/claude-code), settings-pane switch + bubble model capsule sync", async () => {
  let cfg = { ...SETTINGS };
  const h = await mounted((a, p) => {
    if (a === "companion:config:get") return { ok: true, config: cfg };
    if (a === "companion:config:set") {
      const patch = p.config || {};
      cfg = { ...cfg, ...patch, redaction: { ...cfg.redaction, ...patch.redaction }, supervision: { ...cfg.supervision, ...patch.supervision } };
      return { ok: true, config: cfg };
    }
    return defaultRpc(a, p);
  });
  eq(h.hooks.narrowSettings({}).effort, "max");
  eq(h.hooks.narrowSettings({ backend: "codex", modelId: "gpt-6.3-astra", effort: "max" }).backend, "codex");
  eq(MODELS.length, 11);
  eq(MODELS.filter((m) => m.backend === "codex").length, 3);

  const hm = await mounted((a, p) => a === "companion:models:list"
    ? { ok: true, models: [{ backend: "bogus", modelId: "bad-model", effort: "low", default: false }, { backend: "codex", modelId: "gpt-6.2-sol", effort: "high", default: false }] }
    : defaultRpc(a, p));
  change(hm, "Backend", "codex"); await sleep();
  const filteredPatch = rpcCalls(hm, "config:set").at(-1).config;
  eq(filteredPatch.backend, "codex"); eq(filteredPatch.modelId, "gpt-6.2-sol"); eq(filteredPatch.effort, "high");
  const filteredHtml = pane(hm, true).innerHTML;
  includes(filteredHtml, "gpt-6.2-sol"); excludes(filteredHtml, "bad-model", "bogus");
  hm.instance.dispose();

  includes(pane(h, true).innerHTML, 'value="codex"');
  change(h, "Backend", "codex"); await sleep();
  const codexPatch = rpcCalls(h, "config:set").at(-1).config;
  eq(codexPatch.backend, "codex"); eq(codexPatch.modelId, "gpt-6.3-astra"); eq(codexPatch.effort, "max");

  h.mountComposer(); openBubble(h); await sleep();
  // V6: bottom composer removes backend/effort/modelOverride selects; inline settings page handles backend/model/effort via config:set.
  eq(bubble(h).querySelector('[data-bubble-setting="backend"]'), null);
  eq(bubble(h).querySelector('[data-bubble-setting="effort"]'), null);
  eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null);
  change(h, "Backend", "claude-code"); await sleep();
  const ccPatch = rpcCalls(h, "config:set").at(-1).config;
  eq(ccPatch.backend, "claude-code"); eq(ccPatch.modelId, "muse/muse-ember-1.1[1m]"); eq(ccPatch.effort, "max");
  navPage(h, "settings"); await sleep();
  const studioHtml = bubble(h).querySelector(".t3-comp-page-slot").innerHTML;
  includes(studioHtml, 'data-studio-setting="backend"', 'data-studio-setting="modelId"', 'data-studio-setting="effort"', "muse/muse-ember-1.1[1m]");
  change(h, "Effort", "high"); await sleep();
  eq(rpcCalls(h, "config:set").at(-1).config.effort, "high");
  h.instance.dispose();
});

test("Wave4B: sidechat default, welcome quick chips, starter-next director ask, and body deduplication", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root); ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));
  const css = h.styles.join("\n");
  includes(css, ".t3-comp-bubble.is-sidechat{position:fixed;top:52px;right:12px;bottom:14px;width:416px", ".t3-comp-bubble.is-floating{position:fixed;right:16px;bottom:88px;width:400px");
  const baseRule = css.match(/\.t3-comp-bubble\{([^}]*)\}/)?.[1] ?? "";
  includes(baseRule, "width:392px");

  const welcomeHtml = bubble(h).innerHTML;
  includes(welcomeHtml, "问进度", "查更好方案", "查漏防偏", 'data-bubble-action="starter-progress"', 'data-bubble-action="starter-scout"', 'data-bubble-action="starter-check"');
  excludes(welcomeHtml, "老板好，今天先看哪块？", "我是你的技术总裁。");

  syntheticAction(h, "starter-next"); await sleep();
  const call = rpcCalls(h, "analyze").at(-1);
  ok(call); eq(call.mode, "director"); ok(call.text.includes("下一步"));
  const afterHtml = bubble(h).innerHTML;
  eq(afterHtml.split("还差自测").length - 1, 1);
  includes(afterHtml, 'data-bubble-action="history-fill-draft"', 'data-bubble-action="evidence"');
  excludes(afterHtml, 'data-bubble-action="primary"');
  h.instance.dispose();

  const h2 = await mounted();
  h2.mountComposer(); click(h2, "analyze"); await sleep();
  const verdictHtml = bubble(h2).innerHTML;
  ok(verdictHtml.split("还差自测").length - 1 >= 1);
  includes(verdictHtml, "t3-comp-bubble-body");
  h2.instance.dispose();
});

test("Wave4B: toggle-dock switches sidechat/floating and resize handle clamps and cleans up listeners", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root); ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));

  syntheticAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-sidechat")); ok(!root.classList.contains("is-floating"));
  syntheticAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));

  const handle = bubble(h).querySelector(".t3-comp-resize-handle");
  ok(handle);
  root._rect.width = 416;
  handle.dispatch("pointerdown", { clientX: 400, pointerId: 1, preventDefault() {} });
  handle.dispatch("pointermove", { clientX: 300 });
  eq(root.style.width, "516px");
  handle.dispatch("pointermove", { clientX: -500 });
  eq(root.style.width, "640px");
  handle.dispatch("pointerup", { pointerId: 1 });
  eq(handle._listeners.get("pointermove")?.size ?? 0, 0);
  eq(handle._listeners.get("pointerup")?.size ?? 0, 0);

  handle.dispatch("pointerdown", { clientX: 400, pointerId: 2, preventDefault() {} });
  bubbleAction(h, "close"); await sleep();
  eq(handle._listeners.get("pointermove")?.size ?? 0, 0);
  eq(handle._listeners.get("pointerup")?.size ?? 0, 0);

  openBubble(h); await sleep();
  const handle2 = bubble(h).querySelector(".t3-comp-resize-handle");
  ok(handle2);
  handle2.dispatch("pointerdown", { clientX: 400, pointerId: 3, preventDefault() {} });
  h.instance.dispose();
  eq(handle2._listeners.get("pointermove")?.size ?? 0, 0);
  eq(handle2._listeners.get("pointerup")?.size ?? 0, 0);
});

// ---- Wave4B R2 (R1 P1-01..03 + NOTE1..5): red before the fix ----
test("Wave4B R2 P1-01: config write in flight disables entries/selects and blocks ask/advisor/handoff until saved", async () => {
  const gate = deferred();
  let cfg = { ...SETTINGS };
  const h = await mounted(async (a, p) => {
    if (a === "companion:config:get") return { ok: true, config: cfg };
    if (a === "companion:config:set") {
      await gate.promise;
      const patch = p.config || {};
      cfg = { ...cfg, ...patch, redaction: { ...cfg.redaction, ...patch.redaction }, supervision: { ...cfg.supervision, ...patch.supervision } };
      return { ok: true, config: cfg };
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const advisorBefore = rpcCalls(h, "advisor:run").length;
  const refreshBefore = rpcCalls(h, "brief:refresh").length;
  const configBefore = rpcCalls(h, "config:set").length;
  change(h, "Backend", "codex"); await sleep(20);
  eq(rpcCalls(h, "config:set").length, configBefore + 1);
  const askBtn = bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
  ok(askBtn); eq(askBtn.disabled, true);
  eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null);
  setBubbleInput(h, "配置中提问");
  bubbleAction(h, "bubble-ask"); await sleep(20);
  eq(rpcCalls(h, "analyze").length, analyzeBefore);
  eq(bubbleInput(h).value, "配置中提问");
  syntheticAction(h,"quick-advisor"); await sleep(20);
  eq(rpcCalls(h, "advisor:run").length, advisorBefore);
  click(h, "brief-refresh"); await sleep(20);
  eq(rpcCalls(h, "brief:refresh").length, refreshBefore);
  gate.resolve(); await sleep(40);
  eq(askBtn.disabled, false);
  h.instance.dispose();
});

test("Wave4B R2 P1-02: backend/model/effort change during in-flight analyze is ignored and select restored, never config:set", async () => {
  const gate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith(":analyze")) await gate.promise;
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  setBubbleInput(h, "分析中问题");
  bubbleAction(h, "bubble-ask"); await sleep(20);
  eq(rpcCalls(h, "analyze").length, 1);
  eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null);
  eq(bubble(h).querySelector('[data-bubble-setting="backend"]'), null);
  eq(bubble(h).querySelector('[data-bubble-setting="effort"]'), null);
  const legacyCapsule = h.document.createElement("select");
  legacyCapsule.setAttribute("data-bubble-setting", "modelOverride");
  legacyCapsule.value = "muse-ember-1.0";
  bubble(h).dispatch("change", { target: legacyCapsule }); await sleep(20);
  eq(rpcCalls(h, "session:apply").length, 0);
  eq(rpcCalls(h, "config:set").length, 0);
  gate.resolve(); await sleep(30);
  eq(rpcCalls(h, "session:apply").length, 0);
  eq(rpcCalls(h, "config:set").length, 0);
  h.instance.dispose();
});

test("Wave4B R2 P1-03: autopilot bar fixed outside scroll container; scroll preserved except on new turns", async () => {
  const { h, m } = await m8AutopilotHarness(v3Execution);
  await sleep(200);
  const html = bubble(h).innerHTML;
  const topbarIdx = html.indexOf("t3-comp-topbar");
  const autopilotIdx = html.indexOf("t3-comp-l2-bar");
  const scrollIdx = html.indexOf("t3-comp-bubble-scroll");
  ok(topbarIdx >= 0 && autopilotIdx > topbarIdx && scrollIdx > autopilotIdx, "L2 bar must sit between topbar and scroll div");
  includes(html, "立即暂停");

  h.instance.dispose(); m.shell.remove();
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  includes(renderSrc, "export function renderBubbleTopMarkup", "renderChatTopBar(vm, helpers) + renderL2PauseBar(vm, helpers)", '`<div class="t3-comp-bubble-scroll">` + scrollBody');
  excludes(renderSrc, '`<div class="t3-comp-bubble-scroll">` + autopilotBar + scrollBody');
  const bubbleSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble.ts"), "utf8");
  includes(bubbleSrc, "lastTurnsCount", "prevScrollTop", "nextTurnsCount > lastTurnsCount", "Math.min(prevScrollTop, sc.scrollHeight)");
  ok((bubbleSrc.split("lastTurnsCount = 0").length - 1) >= 2, "lastTurnsCount reset in hide() and dispose()");
});

test("Wave4B R2 NOTE-1: ask body deduped via bodyInTurns only; later verdict with same text still shows body", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  syntheticAction(h, "starter-next"); await sleep();
  eq(bubble(h).innerHTML.split("还差自测").length - 1, 1);
  click(h, "analyze"); await sleep();
  eq(bubble(h).innerHTML.split("还差自测").length - 1, 2);
  includes(bubble(h).innerHTML, "t3-comp-bubble-body");
  h.instance.dispose();
  const flowSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-flow.ts"), "utf8");
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  includes(flowSrc, "bodyInTurns: true");
  includes(renderSrc, "bodyInTurns", "!vm.bodyInTurns");
});

test("Wave4B R2 NOTE-2: starter pills preserve unsent draft; normal ask still clears; welcome gate complete", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  setBubbleInput(h, "我还没发出去的草稿");
  bubbleAction(h, "starter-check"); await sleep();
  eq(bubbleInput(h).value, "我还没发出去的草稿");
  setBubbleInput(h, "正式问题");
  bubbleAction(h, "bubble-ask"); await sleep();
  eq(rpcCalls(h, "analyze").at(-1).mode, "director");
  eq(bubbleInput(h).value, "");
  h.instance.dispose();
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  includes(renderSrc, "turnList.length === 0 && !historyHtml && !bodyHtml && !vm.loadingText && !vm.errorText && !vm.strategyCandidateHtml", "export function renderBubbleTrayMarkup");
  const flowSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-flow.ts"), "utf8");
  includes(flowSrc, "runAsk(t, false)");
});

test("Wave4B R2 NOTE-3/5: floating height capped for 640px windows; dark user turn contrast", async () => {
  const h = await mounted();
  const css = h.styles.join("\n");
  includes(css, ".t3-comp-bubble.is-floating{position:fixed;right:16px;bottom:88px;width:400px;max-width:calc(100vw - 32px);height:auto;min-height:min(360px,calc(100vh - 200px));max-height:min(560px,calc(100vh - 150px))");
  includes(css, "@media (prefers-color-scheme:dark){.t3-comp-ask-turn.is-user{background:rgba(37,99,235,.32);color:#f8fafc}}");
  h.instance.dispose();
});

test("Wave4B R2 NOTE-4: resize drag listens to lostpointercapture and cleans up on capture loss", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  const handle = bubble(h).querySelector(".t3-comp-resize-handle");
  ok(handle);
  handle.dispatch("pointerdown", { clientX: 400, pointerId: 7, preventDefault() {} });
  eq(handle._listeners.get("lostpointercapture")?.size ?? 0, 1);
  handle.dispatch("lostpointercapture", { pointerId: 7 });
  eq(handle._listeners.get("pointermove")?.size ?? 0, 0);
  eq(handle._listeners.get("pointerup")?.size ?? 0, 0);
  eq(handle._listeners.get("lostpointercapture")?.size ?? 0, 0);
  h.instance.dispose();
});

test("Wave4B R2 source contract: isConfigBusy/isOpBusy/isAnyBusy, setSelectDisabled, busy-disabled selects, entry guards", () => {
  const flowSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-flow.ts"), "utf8");
  const chatViewSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/chat-view.ts"), "utf8");
  const bubbleSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble.ts"), "utf8");
  includes(flowSrc, 'state.busyOp === "config"', "isConfigBusy", "isOpBusy", "isAnyBusy()", "busy: isAnyBusy()");
  ok((flowSrc.split("if (isConfigBusy()").length - 1) >= 4, "config-busy entry guards on analyze/rewrite/advisor/handoff");
  includes(bubbleSrc, "setBtnDisabled", "setBtnDisabled(s.askBtn, busy)");
});

for (const [supervise, succeeds] of [["stop", true], ["start", false]]) {
  test(`Wave4B R3 P1-01: supervise:${supervise} cannot unlock a pending backend save (${succeeds ? "success" : "failure"})`, async t => {
    const gate = deferred();
    let cfg = SETTINGS, mounting = true;
    const h = await mounted(async (a, p) => {
      if (a === "companion:config:get") return { ok: true, config: cfg };
      if (a === "companion:supervise:start" && supervise === "start" && mounting) return { ok: true, supervising: false };
      if (a === "companion:config:set") {
        await gate.promise;
        if (!succeeds) return { ok: false, error: { code: "COMPANION_UNAVAILABLE", message: "save failed" } };
        cfg = defaultRpc(a, p).config;
        return { ok: true, config: cfg };
      }
      return defaultRpc(a, p);
    });
    mounting = false;
    t.after(() => { gate.resolve(); h.instance.dispose(); });
    h.mountComposer(); openBubble(h); await sleep();
    // Wave2: pending backend save driven from the settings pane; bubble capsule carries busy state.
    change(h, "Backend", "codex");
    await flushRpc();
    eq(rpcCalls(h, "config:set").length, 1);
    eq(rpcCalls(h, "config:set")[0].config.backend, "codex");
    navPage(h, "arch"); await flushRpc(); navPage(h, "chat"); await flushRpc();
    const askBtn = bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
    ok(askBtn);
    eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null);
    eq(askBtn.disabled, true);
    const before = rpcCalls(h, "supervise:" + supervise).length;
    click(h, supervise === "stop" ? "supervise-stop" : "supervise-start");
    await flushRpc();
    eq(rpcCalls(h, "supervise:" + supervise).length, before + 1);
    eq(askBtn.disabled, true, "supervision finished before config:set");
    includes(pane(h).innerHTML, supervise === "start" ? "L1 连续监工进行中" : "连续监工未开启");
    const starterBtn = bubble(h).querySelector('[data-bubble-action="starter-check"]');
    ok(starterBtn); eq(starterBtn.disabled, true);
    bubbleAction(h, "starter-check");
    const draft = "切换底座时保留这句";
    const el = setBubbleInput(h, draft);
    bubbleAction(h, "bubble-ask"); submitBubble(h, el);
    click(h, "brief-refresh");
    click(h, "analyze"); click(h, "advisor-run");
    input(h, "RewriteText", draft); click(h, "rewrite-submit");
    await flushRpc();
    for (const action of ["analyze", "advisor:run", "rewrite", "brief:refresh"]) eq(rpcCalls(h, action).length, 0, action);
    eq(bubbleInput(h).value, draft);
    gate.resolve(); await flushRpc(); await flushRpc();
    eq(rpcCalls(h, "config:set").length, 1);
    eq(askBtn.disabled, false);
    includes(pane(h, true).innerHTML, `option value="${cfg.backend}" selected`);
    eq(bubbleInput(h).value, draft);
    bubbleAction(h, "bubble-ask"); await flushRpc();
    eq(rpcCalls(h, "analyze").length, 1);
    eq(rpcCalls(h, "analyze")[0].text, draft);
    includes(bubble(h).innerHTML, "还差自测");
  });
}

// Only an authorized L2 thread can have a pending automatic director in the HUD.
const l2DirectorConfig = () => ({ ok: true, config: { ...SETTINGS, supervision: { ...SETTINGS.supervision, l2AutoSendExperimental: true } } });
// ---- Wave 5: background auto ops never lock manual send; supervision order; ghost visibility; zero-seam mascot ----
test("Wave5 P1: hanging automatic director never locks send/selectors; manual ask preempts via companion:cancel before analyze", async () => {
  const gate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith("config:get")) return l2DirectorConfig();
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 0, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a === "companion:cancel") gate.resolve();
    if (a.endsWith(":analyze") && p.automatic) await gate.promise;
    return defaultRpc(a, p);
  });
  await sleep(60);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 1);
  excludes(bubble(h).innerHTML, "正在请 Gemini.app Neon 外援深度梳理");
  h.mountComposer(); openBubble(h); await sleep(20);
  excludes(bubble(h).innerHTML, "正在请 Gemini.app Neon 外援深度梳理");
  const askBtn = () => bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
  const sel = (name) => bubble(h).querySelectorAll(`[data-bubble-setting="${name}"]`);
  ok(askBtn()); eq(askBtn().disabled, false);
  eq(sel("modelOverride").length, 0);
  eq(sel("backend").length, 0); eq(sel("effort").length, 0);
  const starter = bubble(h).querySelector('[data-bubble-action="starter-check"]');
  ok(starter); eq(starter.disabled, false);
  const cancelBefore = rpcCalls(h, "cancel").length;
  const analyzeBefore = rpcCalls(h, "analyze").length;
  setBubbleInput(h, "外援忙时也要发出去");
  bubbleAction(h, "bubble-ask"); await sleep(40);
  eq(rpcCalls(h, "cancel").length, cancelBefore + 1);
  eq(rpcCalls(h, "analyze").length, analyzeBefore + 1);
  const manual = rpcCalls(h, "analyze").at(-1);
  eq(manual.automatic, false); ok(manual.text.includes("外援忙时"));
  const actions = h.calls.map((c) => c.action);
  ok(actions.lastIndexOf("companion:cancel") < actions.lastIndexOf("companion:analyze"), "cancel must release the queue before manual analyze");
  includes(bubble(h).innerHTML, "还差自测");
  gate.resolve(); await sleep(40);
  includes(bubble(h).innerHTML, "还差自测");
  excludes(bubble(h).innerHTML, "外援深度建议", "没有跑偏，先补自测再收尾");
  h.instance.dispose();
});

test("Wave5 P2: supervision runs director; retired advisor radar never fires after it", async () => {
  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const mk = (trace, analyzedThrough, state) => createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return l2DirectorConfig();
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state, changed: 1, blocked: 0 }, analyzedThrough, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000, advisorHint: hint };
    if (a.endsWith(":analyze")) trace.push(`analyze:${p.mode}`);
    if (a.endsWith("advisor:run")) trace.push("advisor");
    return a.endsWith(":analyze") ? { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 } : defaultRpc(a, p);
  } });
  const trace1 = [];
  const h1 = mk(trace1, 5, "candidate_done");
  const m1 = h1.mountComposer(); h1.instance = await mountPlugin(h1); await sleep(300);
  deep(trace1, ["analyze:director"], "retired radar must not append an automatic advisor after the director");
  h1.instance.dispose(); m1.shell.remove();
  const trace2 = [];
  const h2 = mk(trace2, 10, "idle");
  const m2 = h2.mountComposer(); h2.instance = await mountPlugin(h2); await sleep(300);
  deep(trace2, [], "director-ineligible + retired radar = no automatic calls at all");
  eq(rpcCalls(h2, "analyze").filter((p) => p.automatic).length, 0);
  h2.instance.dispose(); m2.shell.remove();
});

test("Wave5 P2: ghost survives visibility hidden; show during hidden replays on visible and Tab fills", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const docTrack = trackDocument(h.document);
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document,
    window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  eq(ctrl.show("切窗前预测", { sequence: 31 }), true);
  ok(h.document.getElementById("t3-hud-prompt-ghost"));
  h.document.hidden = true; docTrack.fire("visibilitychange");
  ok(h.document.getElementById("t3-hud-prompt-ghost"));
  eq(ctrl.isVisible(), true);
  includes(ctrl.currentText() ?? "", "切窗前预测");
  h.document.hidden = false; docTrack.fire("visibilitychange");
  ok(h.document.getElementById("t3-hud-prompt-ghost"));
  h.document.hidden = true;
  eq(ctrl.show("后台预测词", { sequence: 32 }), false);
  h.document.hidden = false; docTrack.fire("visibilitychange");
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost); includes(ghost.textContent, "后台预测词");
  let prevented = false;
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() { prevented = true; }, stopImmediatePropagation() {} });
  eq(prevented, true); deep(fills, ["后台预测词"]);
  h.document.hidden = true;
  eq(ctrl.show("不应复活", { sequence: 33 }), false);
  ctrl.clear();
  h.document.hidden = false; docTrack.fire("visibilitychange");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  eq(ctrl.show("恢复后预测", { sequence: 33 }), true);
  ctrl.dispose();
  m.shell.remove();
});

test("Wave5 P3/P4/P5: zero-seam mascot grow-from-border, double-dot removal, opaque sidechat, nowrap cancel", async () => {
  const h = await mounted();
  const css = h.styles.join("\n");
  const stageRule = css.match(/\.t3-comp-upper-stage\{([^}]*)\}/)?.[1] ?? "";
  includes(stageRule, "height:64px", "overflow:hidden");
  const light = "background:linear-gradient(180deg,var(--t3-comp-bg,#ffffff) 0%,var(--t3-comp-bg,#ffffff) 52%,#eef5ff 100%)";
  const dark = "background:linear-gradient(180deg,var(--t3-comp-bg,#18181b) 0%,var(--t3-comp-bg,#18181b) 56%,#172033 100%)";
  includes(css,
    ".t3-comp-body-mover{position:relative;left:-3px;top:0;width:86px;height:70px;transform-origin:50% 100%;will-change:transform;transition:transform .34s}",
    ".t3-comp-body-img{position:absolute;inset:0;width:86px;height:70px;object-fit:contain;",
    "@keyframes t3-comp-h-breathe{0%,100%{transform:translateY(2px) rotate(-1.4deg) scale(1,1)}50%{transform:translateY(0) rotate(1.4deg) scale(1.015,.985)}}",
    "@keyframes t3-comp-h-think-sway{0%,100%{transform:translateY(2px) rotate(-2.5deg)}50%{transform:translateY(-1px) rotate(2.5deg)}}",
    "@keyframes t3-comp-h-warn-wiggle{0%,100%{transform:translateY(2px) rotate(0deg)}25%{transform:translateY(1px) rotate(-4deg)}75%{transform:translateY(1px) rotate(4deg)}}",
    "@keyframes t3-comp-h-wait-tilt{0%,100%{transform:translateY(3px) rotate(-7deg)}50%{transform:translateY(3px) rotate(-10deg)}}",
    "@keyframes t3-comp-h-typing-lean{0%,100%{transform:translateY(2px) rotate(-1.5deg)}50%{transform:translateY(4px) rotate(1.5deg)}}",
    "@keyframes t3-comp-h-jelly{0%{transform:translateY(1px) scale(1,1)}28%{transform:translateY(2px) scale(1.14,.84)}54%{transform:translateY(0) scale(.94,1.06)}78%{transform:translateY(1px) scale(1.04,.97)}100%{transform:translateY(1px) scale(1,1)}}",
    '.t3-comp-hybrid[data-hybrid-state="waiting"] .t3-comp-body-mover{transform:translateY(3px) rotate(-8deg)}',
    light, dark,
    ".t3-comp-bubble-loading button{flex:none;white-space:nowrap}",
  );
  ok(css.split(light).length - 1 >= 2, "opaque light gradient on sidechat and floating");
  ok(css.split(dark).length - 1 >= 2, "opaque dark gradient on sidechat and floating");
  excludes(css, "t3-comp-fx-think", "t3-comp-td1", "t3-comp-td2", "t3-comp-td3", "rgba(219,234,254,.55)", "rgba(30,58,138,.28)");
  const hybridSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/muse-hybrid.ts"), "utf8");
  excludes(hybridSrc, "t3-comp-fx-think", "t3-comp-td1");
  includes(hybridSrc, "t3-comp-fx-zzz", "t3-comp-fx-heart");
  const chatViewSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/chat-view.ts"), "utf8");
  excludes(chatViewSrc, '"···"');
  const base = { busyOp: null, verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 0, autopilotEnabled: false };
  eq(h.hooks.deriveMicroPill({ ...base, busyOp: "advisor" }), null);
  eq(h.hooks.deriveMicroPill({ ...base, busyOp: "analyze" }), null);
  h.instance.dispose();
});

// ---- Wave 5 R2: cancel barrier / automatic ownership / countdown draft lock (red before the fix) ----
test("Wave5 R2 P1-01: manual analyze waits for the cancel barrier; cancel or thread-switch during the wait never emits it", async () => {
  const mkHanging = async () => {
    const advisorGate = deferred(), cancelGate = deferred();
    const h = await mounted(async (a, p) => {
      if (a.endsWith("config:get")) return l2DirectorConfig();
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 0, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
      if (a.endsWith(":analyze") && p.automatic) await advisorGate.promise;
      if (a === "companion:cancel") { advisorGate.resolve(); await cancelGate.promise; }
      return defaultRpc(a, p);
    });
    await sleep(60);
    eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 1, "hanging automatic director must be in flight");
    h.mountComposer(); openBubble(h); await sleep(20);
    const manualCount = () => rpcCalls(h, "analyze").filter((p) => p.automatic === false).length;
    return { h, advisorGate, cancelGate, manualCount, cancelBefore: rpcCalls(h, "cancel").length, manualBefore: manualCount() };
  };
  // A: delayed cancel must gate the manual analyze; a second send during the wait is blocked.
  {
    const { h, advisorGate, cancelGate, manualCount, cancelBefore, manualBefore } = await mkHanging();
    setBubbleInput(h, "取消没回来前别发 analyze");
    bubbleAction(h, "bubble-ask"); await sleep(50);
    eq(rpcCalls(h, "cancel").length, cancelBefore + 1, "preempt must emit exactly one companion:cancel");
    eq(manualCount(), manualBefore, "manual analyze must not be emitted before companion:cancel resolves");
    setBubbleInput(h, "屏障等待中第二发不应发出");
    bubbleAction(h, "bubble-ask"); await sleep(30);
    eq(manualCount(), manualBefore, "second send during the cancel barrier must stay blocked");
    eq(rpcCalls(h, "cancel").length, cancelBefore + 1);
    cancelGate.resolve(); await sleep(60);
    eq(manualCount(), manualBefore + 1);
    const actions = h.calls.map((c) => c.action);
    ok(actions.lastIndexOf("companion:cancel") < actions.lastIndexOf("companion:analyze"), "cancel must complete before manual analyze is emitted");
    advisorGate.resolve(); await sleep(30); h.instance.dispose();
  }
  // B: pressing bubble-cancel during the barrier aborts the pending manual analyze.
  {
    const { h, advisorGate, cancelGate, manualCount, manualBefore } = await mkHanging();
    setBubbleInput(h, "取消期间的问询不应落盘");
    bubbleAction(h, "bubble-ask"); await sleep(50);
    eq(manualCount(), manualBefore, "manual analyze must wait behind the cancel barrier");
    bubbleAction(h, "bubble-cancel"); await sleep(30);
    cancelGate.resolve(); await sleep(60);
    eq(manualCount(), manualBefore, "bubble-cancel during the barrier must drop the manual analyze, never emit it late");
    advisorGate.resolve(); await sleep(30); h.instance.dispose();
  }
  // C: switching thread during the barrier aborts the pending manual analyze.
  {
    const { h, advisorGate, cancelGate, manualCount, manualBefore } = await mkHanging();
    setBubbleInput(h, "切线程后旧问询不应发出");
    bubbleAction(h, "bubble-ask"); await sleep(50);
    eq(manualCount(), manualBefore, "manual analyze must wait behind the cancel barrier");
    local(h, "t3"); await sleep(30);
    cancelGate.resolve(); await sleep(60);
    eq(manualCount(), manualBefore, "thread switch during the barrier must drop the manual analyze");
    advisorGate.resolve(); await sleep(30); h.instance.dispose();
  }
});

test("Wave5 R2 P1-02: consecutive-missing stall pauses autopilot without advisor; in-flight automatic director is cancelled exactly once by manual send", async () => {
  let seq = 10;
  const advisorGate = deferred();
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a === "companion:cancel") advisorGate.resolve();
    if (a.endsWith(":analyze") && p.automatic) { if (seq === 11) await advisorGate.promise; return { ok: true, analysis: missingFinalR2, executionDraft: FILL_TEMPLATE, revision: 3, rounds: 1 }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "手动问询已发出", refs: [], primary_action: null }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(250);
  includes(bubble(h).innerHTML, "立即暂停");
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 0);
  seq = 11; click(h, "refresh"); await sleep(200);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic && p.mode === "director").length, 2);
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 0, "stall must pause without any automatic advisor escalation");
  eq(h.instance.snapshot().companionBusy, "analyze", "the hanging automatic director owns busy until manual preempt resolves it");
  const cancelBefore = rpcCalls(h, "cancel").length;
  const manualBefore = rpcCalls(h, "analyze").filter((p) => p.automatic === false).length;
  setBubbleInput(h, "外援在途时手动发送");
  bubbleAction(h, "bubble-ask"); await sleep(80);
  eq(rpcCalls(h, "cancel").length, cancelBefore + 1, "manual send must preempt the in-flight automatic advisor with exactly one cancel");
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic === false).length, manualBefore + 1);
  const actions = h.calls.map((c) => c.action);
  ok(actions.lastIndexOf("companion:cancel") < actions.lastIndexOf("companion:analyze"), "cancel must be emitted before the manual analyze");
  const manual = rpcCalls(h, "analyze").filter((p) => p.automatic === false).at(-1);
  eq(manual.mode, "director"); ok(manual.text.includes("外援在途时手动发送"));
  includes(bubble(h).innerHTML, "手动问询已发出");
  advisorGate.resolve(); await sleep(40);
  eq(clicks.send, 0);
  h.instance.dispose(); m.shell.remove();
});

test("Wave5 R2 P1-03: autopilot countdown preview and auto-send stay locked to the pending draft (automatic advisor retired)", async () => {
  const DRAFT_A = FILL_TEMPLATE;
  const DRAFT_B = "外援草稿乙BBB请这样补齐";
  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000, advisorHint: hint };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "托管自由文本甲", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null }, executionDraft: FILL_TEMPLATE, revision: 3, rounds: 1 };
    if (a.endsWith("session:apply")) return sessionAttempt(p);
    if (a.endsWith("advisor:run") && p.automatic) return { ok: true, advice: { summary: "外援摘要乙", driftDetected: false, memoryHygieneNeeded: false, nextSuggestion: "外援建议乙BBB", draftPrompt: DRAFT_B }, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0, stop: 0 };
  const stopBtn = h.document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(500);
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 0, "retired radar/advisor must never inject a rival draft");
  includes(bubble(h).innerHTML, "立即暂停", DRAFT_A);
  excludes(bubble(h).innerHTML, DRAFT_B, "外援建议乙BBB");
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  if (ghost) excludes(ghost.textContent ?? "", DRAFT_B);
  eq(clicks.send, 0);
  await sleep(3400);
  eq(clicks.send, 1); eq(clicks.stop, 0);
  eq(m.calls.dispatch.at(-1).text, DRAFT_A, "countdown expiry must auto-send the locked pending draft A");
  ok(m.calls.dispatch.every((c) => c.text !== DRAFT_B), "advisor draft B must never be filled or sent");
  excludes(bubble(h).innerHTML, DRAFT_B, "外援建议乙BBB");
  h.instance.dispose(); m.shell.remove();
});

// Wave5 R3: advance only the bundle's four-second cancellation deadline.
async function stalledCancelHarness(t) {
  const timers = new Set(), never = new Promise(() => {});
  let cancels = 0;
  const h = makeHarness(dom, sandbox => {
    sandbox.setTimeout = (fn, ms, ...args) => {
      if (ms !== 4000) return setTimeout(fn, ms, ...args);
      const timer = { fire: fn, unref() { this.unrefed = true; } };
      timers.add(timer);
      return timer;
    };
    sandbox.clearTimeout = id => { if (!timers.delete(id)) clearTimeout(id); };
    vm.runInNewContext(uiSource, sandbox, { filename: "ui.js" });
  }, { rpcHandler: (a, p) => {
    if (a === "companion:advisor:run" || (a === "companion:cancel" && ++cancels === 1)) return never;
    return defaultRpc(a, p);
  } });
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());
  h.mountComposer(); openBubble(h);
  const ask = text => { setBubbleInput(h, text); bubbleAction(h, "bubble-ask"); };
  const send = () => bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
  syntheticAction(h,"quick-advisor"); await sleep(0);
  eq(rpcCalls(h, "advisor:run").length, 1);
  bubbleAction(h, "bubble-cancel");
  ask("取消未确认，不能发出");
  eq(rpcCalls(h, "cancel").length, 1);
  eq(send().disabled, true);
  return { h, timers, ask, send };
}

test("Wave5 R3: a hung cancel times out without sending, unlocks the bubble and allows a fresh cancel and retry", async t => {
  const { h, timers, ask, send } = await stalledCancelHarness(t);
  for (const timer of timers) { eq(timer.unrefed, true); timer.fire(); }
  await sleep(0);
  eq(rpcCalls(h, "analyze").length, 0);
  eq(send().disabled, false, "deadline must release the manual send button");
  includes(bubble(h).innerHTML, "小助手思考超时了");
  excludes(bubble(h).innerHTML, "正在结合项目和对话梳理");
  eq(timers.size, 0);
  syntheticAction(h,"quick-advisor");
  bubbleAction(h, "bubble-cancel");
  ask("确认取消后重试"); await sleep(0);
  eq(rpcCalls(h, "cancel").length, 2);
  deep(rpcCalls(h, "analyze").map(p => p.text), ["确认取消后重试"]);
  includes(bubble(h).innerHTML, "还差自测");
  excludes(bubble(h).innerHTML, "小助手思考超时了");
  eq(send().disabled, false);
  eq(timers.size, 0);
});

test("Wave5 R3: a second cancel replaces the stuck barrier immediately, and route reset clears its timer", async t => {
  const { h, timers, ask } = await stalledCancelHarness(t);
  const [first] = timers;
  bubbleAction(h, "bubble-cancel");
  eq(timers.has(first), false);
  ask("不等旧取消"); await sleep(0);
  deep(rpcCalls(h, "analyze").map(p => p.text), ["不等旧取消"]);
  eq(timers.size, 0);
  syntheticAction(h,"quick-advisor");
  bubbleAction(h, "bubble-cancel");
  ask("切换后不能发出");
  eq(timers.size, 1);
  local(h, "cancel-reset");
  eq(timers.size, 0);
  await sleep(0);
  eq(rpcCalls(h, "analyze").length, 1);
});

// ---- Wave 6B: dual view tabs + zero-burden auto-memory capsule + steward memory cards ----
const W6B_CLAIM_A = { ...CLAIM_EVIL, id: "w6a", kind: "prohibition", polarity: "forbid", actor: "human", status: "anchored", text: "绝不推倒老库", sourceMessageId: "mw6a", supersedesId: null };
const W6B_CLAIM_B = { ...CLAIM_EVIL, id: "w6b", kind: "correction", polarity: "require", actor: "human", status: "anchored", text: "报表改走清爽风", sourceMessageId: "mw6b", supersedesId: "w6old" };
const W6B_HINT_RUNNING = { available: true, triggerReason: null, cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3, advisorRunning: true };
const W6B_BRIEF_NEW = { ...BRIEF, confirmedRules: [...BRIEF.confirmedRules, { id: "rule-new6b", text: "六B新沉淀红线", kind: "prohibition", polarity: "forbid" }] };

test("Wave6B: humanizeAdvisorTrigger project_bootstrap + privacy lock replaces steward banner", async () => {
  const { hooks } = await mounted();
  eq(hooks.humanizeAdvisorTrigger("project_bootstrap", (zh) => zh), "首次项目基线梳理");
  const hRun = await mounted((a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), advisorHint: W6B_HINT_RUNNING } : defaultRpc(a, p));
  hRun.mountComposer(); openBubble(hRun); await sleep();
  bubbleAction(hRun, "view-steward"); await sleep();
  includes(bubble(hRun).innerHTML, "🔒 小人独立记忆 · 主会话默认 0 可见"); excludes(bubble(hRun).innerHTML, "项目总管正在后台全面盘点");
  const hNext = await mounted((a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), advisorHint: { ...W6B_HINT_RUNNING, advisorRunning: false, nextAdvisorTurnsRemaining: 7.6 } } : defaultRpc(a, p));
  hNext.mountComposer(); openBubble(hNext); await sleep();
  bubbleAction(hNext, "view-steward"); await sleep();
  includes(bubble(hNext).innerHTML, "第 3 层 · 监工观察"); excludes(bubble(hNext).innerHTML, "项目总管待命中");
  const hDef = await mounted();
  hDef.mountComposer(); openBubble(hDef); await sleep();
  bubbleAction(hDef, "view-steward"); await sleep();
  includes(bubble(hDef).innerHTML, "第 1 层 · 项目战略卡"); excludes(bubble(hDef).innerHTML, "自动全面盘点一次");
});

test("Wave6B: 36px topbar tabs, amber attention dot (0 numeric badge), three-layer memory book, view-steward sync", async () => {
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  includes(bubble(h).innerHTML, "t3-comp-topbar", "侧聊", "接手与规矩", 'data-page="chat"', 'data-page="memory"');
  excludes(bubble(h).innerHTML, "t3-comp-view-tabs", "t3-comp-view-badge", 'class="t3-comp-view-badge">2<');
  ok(!(bubble(h).innerHTML.includes("has-alert")), "no numeric badge; attention class only for real hints");
  click(h, "analyze"); await sleep();
  ok(bubble(h).innerHTML.includes("has-alert"), "missing_items verdict lights the soft amber attention dot");
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "🔒 小人独立记忆 · 主会话默认 0 可见", "第 1 层 · 项目战略卡", "第 2 层 · 当前会话工作态", "第 3 层 · 监工观察"); excludes(bubble(h).innerHTML, "绝不推倒老库", "报表改走清爽风", "一键全部钉进项目", "替代旧要求");
  excludes(bubble(h).innerHTML, "correction require", "prohibition forbid");
  bubbleAction(h, "view-chat"); await sleep();
  excludes(bubble(h).innerHTML, "一键全部钉进项目");
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "🔒 小人独立记忆 · 主会话默认 0 可见");
});

test("Wave6B: inline auto-memory strip retired from chat view; pin/forget live in steward view", async () => {
  const third = { ...W6B_CLAIM_A, id: "w6c", text: "第三条自动记忆" };
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A, { ...W6B_CLAIM_B, supersedesId: null }, third] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  excludes(bubble(h).innerHTML, "t3-comp-mem-strip");
  setBubbleInput(h, "绝不推倒老库"); bubbleAction(h, "bubble-ask"); await sleep(80);
  excludes(bubble(h).innerHTML, "t3-comp-mem-strip", "已自动记下");
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin retired from the chat stream");
  bubbleAction(h, "view-steward"); await sleep();
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin retired from the memory book too");
  eq(bubble(h).querySelector('[data-bubble-action="steward-forget-claim"]'), null, "forget retired from the memory book too");
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-all"]'), null);
  eq(rpcCalls(h, "ledger:confirm").length, 0); eq(rpcCalls(h, "ledger:forget").length, 0);
});

test("Wave6B: bubble memory book never confirms claims; manual add lands in strategy with CAS", async () => {
  const gate = deferred(); let briefGets = 0; let serverBrief = BRIEF;
  const strategy = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.includes(":strategy:")) return strategy(a,p);
    if (a.endsWith("brief:get")) { briefGets++; return briefGets === 2 ? gate.promise.then(() => ({ ok: true, brief: BRIEF, markdown: BRIEF_MARKDOWN })) : { ok: true, brief: serverBrief, markdown: serverBrief === BRIEF ? BRIEF_MARKDOWN : "# 六B交接" }; }
    if (a.endsWith("ledger:confirm")) { serverBrief = W6B_BRIEF_NEW; return { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" }; }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "no per-claim pin in the V3 book");
  excludes(bubble(h).innerHTML, "绝不推倒老库");
  click(h, "refresh"); await sleep(30);
  eq(rpcCalls(h, "ledger:confirm").length, 0, "opening the book must never confirm claims");
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "manual add input present");
  inp.value = "手动沉淀红线"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(80);
  eq(rpcCalls(h, "ledger:confirm").length, 0);
  eq(rpcCalls(h, "strategy:apply").at(-1)?.item.text, "手动沉淀红线");
  eq(rpcCalls(h, "strategy:apply").at(-1)?.baseRevision, 2);
  gate.resolve(); await sleep(40);
  includes(bubble(h).innerHTML, "手动沉淀红线", 'data-rule-id="manual-3"');
  ok(h.toasts.some((t) => t.includes("已记入跨会话项目红线")));
});

test("Wave6B: quick-add rule via click + Enter, dismiss rule; pin-all/forget retired", async () => {
  const strategy = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.includes(":strategy:")) return strategy(a,p);
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
    if (a.endsWith("ledger:confirm")) return { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    if (a.endsWith("ledger:forget")) return { ok: true, revision: 10, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    if (a.endsWith("brief:get")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-all"]'), null, "pin-all retired");
  eq(bubble(h).querySelector('[data-bubble-action="steward-forget-claim"]'), null, "forget retired");
  eq(rpcCalls(h, "ledger:confirm").length, 0); eq(rpcCalls(h, "ledger:forget").length, 0);
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "quick-add rule input present");
  inp.value = "随手红线XYZ"; bubbleAction(h, "steward-add-rule"); await sleep(120);
  eq(rpcCalls(h, "strategy:apply").at(-1)?.item.text, "随手红线XYZ");
  ok(h.toasts.some((t) => t.includes("已记入跨会话项目红线")));
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp2, "quick-add rule input re-rendered");
  inp2.value = "回车红线ABC"; submitBubble(h, inp2); await sleep(120);
  eq(rpcCalls(h, "strategy:apply").at(-1)?.item.text, "回车红线ABC");
  eq(rpcCalls(h, "analyze").length, analyzeBefore);
  bubbleAction(h, "steward-dismiss-rule"); await sleep(120);
  eq(rpcCalls(h, "strategy:apply").at(-1)?.id, "rule-1");
  deep(rpcCalls(h,"strategy:apply").map(p=>[p.op,p.baseRevision]),[["add",2],["add",3],["remove",4]]);
  includes(bubble(h).innerHTML, "回车红线ABC"); excludes(bubble(h).innerHTML, "千万别动老数据");
});

// ---- Wave 6B R2: scope snapshot, exact-id forget, draft/focus survival, busy lock, write-seq, evidence, remote copy, unicode, dark badges ----
test("Wave6B R2 P1-2: retired forget action is absent and sends no ledger RPC", async () => {
  const h = await mounted((a, p) =>
    a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] }
    : a.endsWith("ledger:forget") ? { ok: true, revision: 10, brief: W6B_BRIEF_NEW, markdown: "# x" }
    : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  eq(bubble(h).querySelector('[data-bubble-action="steward-forget-claim"]'), null);
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null);
  await sleep(60);
  eq(rpcCalls(h, "ledger:forget").length, 0);
  eq(rpcCalls(h, "ledger:confirm").length, 0);
});

test("Wave6B R2 P1-1: add-rule late response after silent scope switch never writes or toasts into the new thread", async () => {
  const gate = deferred();
  const strategy = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
    if (a.includes(":strategy:")) return a.endsWith("strategy:apply") ? gate.promise.then(() => strategy(a, p)) : strategy(a, p);
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "切走前写一半"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(40);
  eq(rpcCalls(h, "strategy:apply").length, 1);
  h.ctx.state.context = { threadId: "t-other", environmentId: "local", projectRoot: "/tmp/t-other" };
  h.ctx.state.projectRoot = "/tmp/t-other"; h.ctx.state.threadId = "t-other"; h.ctx.currentThreadId = () => "t-other";
  gate.resolve(); await sleep(160);
  eq(rpcCalls(h, "strategy:apply").length, 1, "only the original in-flight write exists");
  eq(rpcCalls(h, "strategy:apply")[0].threadId, "t1");
  ok(!h.toasts.some((t) => t.includes("已记入")), "no add toast after scope switch");
});

test("Wave6B R2 P1-3: background repaint preserves steward rule draft, focus and caret", async () => {
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.focus(); inp.value = "红线草稿保留XYZ"; bubble(h).dispatch("input", { target: inp });
  inp.selectionStart = 3; inp.selectionEnd = 3;
  click(h, "refresh"); await sleep(80);
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp2, "rule input after repaint");
  eq(inp2.value, "红线草稿保留XYZ");
  eq(h.document.activeElement, inp2);
  eq(inp2.selectionStart, 3);
});

test("Wave6B R2 P1-3: failed add-rule keeps the draft and shows the error above the memory book", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("strategy:apply")) { const e = new Error("bad params"); e.code = "INVALID_PARAMS"; throw e; }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "失败也要留住"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(140);
  eq(rpcCalls(h, "strategy:apply").length, 1);
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]');
  eq(inp2?.value, "失败也要留住");
  const html = bubble(h).innerHTML;
  ok(html.includes("t3-comp-bubble-error"), "error alert rendered in steward view");
  ok(html.indexOf("t3-comp-bubble-error") < html.indexOf("t3-comp-memory-book"), "error renders above the memory book");
});

test("Wave6B R2 P1-3: successful add-rule clears the draft only after success", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("brief:get")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: "# x" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "成功后清空"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(140);
  eq(rpcCalls(h, "strategy:apply").at(-1)?.item.text, "成功后清空");
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]');
  eq(inp2?.value, "");
});

test("Wave6B R2 P1-4: double add-rule click is locked to a single RPC", async () => {
  const gate = deferred();
  const strategy = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
    if (a.endsWith("strategy:apply")) return gate.promise.then(() => strategy(a, p));
    if (a.endsWith("strategy:get")) return strategy(a, p);
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "双击只写一次"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(30);
  bubbleAction(h, "steward-add-rule"); await sleep(30);
  gate.resolve(); await sleep(160);
  eq(rpcCalls(h, "strategy:apply").length, 1);
  eq(h.toasts.filter((t) => t.includes("已记入")).length, 1);
});

test("Wave6B R2 P1-4/Extra1: add-rule refused while a manual ask is busy, draft survives", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("analyze")) return gate.promise.then(() => defaultRpc(a, p));
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "分析忙时草稿"; bubble(h).dispatch("input", { target: inp });
  setBubbleInput(h, "看看进度"); bubbleAction(h, "bubble-ask"); await sleep(40);
  eq(rpcCalls(h, "analyze").length, 1);
  bubbleAction(h, "steward-add-rule"); await sleep(60);
  eq(rpcCalls(h, "strategy:apply").length, 0);
  gate.resolve(); await sleep(180);
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]');
  eq(inp2?.value, "分析忙时草稿");
});

test("Wave6B R2 Extra1: stale dismiss response cannot overwrite a newer brief write", async () => {
  const gate = deferred();
  let strategyGets = 0;
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("brief:get")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: strategyGets > 1 ? "# 六B交接" : BRIEF_MARKDOWN };
    if (a.endsWith("strategy:get")) { strategyGets++; return strategyGets === 1 ? strategyFixture()(a,p) : { ok: true, revision: 2, mode: "stable", items: [], preferences: {}, ephemeral: false }; }
    if (a.endsWith("strategy:apply")) return gate.promise.then(() => ({ ...strategyFixture()(a,p), markdown: "STALE_DISMISS_MD" }));
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-dismiss-rule"); await sleep(40);
  eq(rpcCalls(h, "strategy:apply").length, 1);
  click(h, "brief-refresh"); await sleep(180);
  eq(rpcCalls(h, "brief:refresh").length, 0);
  click(h,"brief-copy"); await sleep(); eq(h.copied.at(-1),"# 六B交接");
  gate.resolve(); await sleep(200);
  click(h,"brief-copy"); await sleep(); eq(h.copied.at(-1),"# 六B交接");
});

test("Wave6B R2 P1-5: evidence opens inside steward view and buttons re-enable afterwards", async () => {
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); } await sleep(180);
  includes(bubble(h).innerHTML, "原话");
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin retired");
  const addBtn = bubble(h).querySelector('[data-bubble-action="steward-add-rule"]'); ok(addBtn, "add-rule button present");
  eq(addBtn.disabled, false);
});

test("Wave6B R2 Extra2: remote memory book is read-only — no add input, no strategy write", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("ledger:confirm")) return { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# x" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  h.hooks.readRemoteProjection = () => fakeRemotePayload();
  switchContext(h, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep(80);
  ensureBubbleOpen(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "🔒 小人独立记忆 · 主会话默认 0 可见");
  eq(bubble(h).querySelector('[data-steward-rule-input="true"]'), null, "no add input on remote");
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin retired on remote too");
  await sleep(60);
  eq(rpcCalls(h, "strategy:apply").length, 0, "remote book never writes strategy");
  ok(!h.toasts.some((t) => t.includes("跨会话生效")));
});

test("Wave6B R2 Extra3: layer-1 strategy text keeps full unicode, never splits a surrogate pair", async () => {
  const uniText = "红线" + "😀".repeat(40);
  const h = await mounted((a, p) => a.endsWith("strategy:get") ? { ok: true, revision: 2, mode: "stable", items: [{ id: "u1", kind: "redline", text: uniText, source: "manual" }], preferences: {}, ephemeral: false } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  setBubbleInput(h, "绝不推倒老库"); bubbleAction(h, "bubble-ask"); await sleep(140);
  excludes(bubble(h).innerHTML, "已自动记下", "t3-comp-mem-strip");
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "红线" + "😀".repeat(10));
  ok(!/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(bubble(h).innerHTML), "no lone surrogates");
});

test("Wave6B R2 Extra4: dark-mode memory badges ship high-contrast light-on-dark rules", async () => {
  const h = await mounted();
  const css = h.styles.join("\n");
  includes(css, "@media (prefers-color-scheme:dark){.t3-comp-mem-badge{color:#f4f4f5");
  for (const sel of [".t3-comp-mem-badge.is-forbid{color:#fecaca", ".t3-comp-mem-badge.is-goal{color:#bbf7d0", ".t3-comp-mem-badge.is-correction{color:#bfdbfe", ".t3-comp-mem-badge.is-done{color:#99f6e4", ".t3-comp-mem-badge.is-gap{color:#fde68a"]) {
    ok(css.includes(sel), "dark badge rule " + sel);
  }
});

// Wave 6B R3: live context can move before the host emits its route event.
function w6bMoveSilently(h, toRemote = false) {
  const threadId = "t-other";
  const context = toRemote ? { ...remote, threadId } : { environmentId: "local", projectRoot: "/tmp/t-other", threadId };
  if (toRemote) h.hooks.readRemoteProjection = () => fakeRemotePayload(threadId);
  Object.assign(h.ctx.state, { context, threadId, projectRoot: context.projectRoot ?? null });
  h.ctx.currentThreadId = () => threadId;
}

function w6bScopeRpc(a, p) {
  if (a.endsWith("strategy:get")) return strategyFixture({...BRIEF,confirmedRules:[{...BRIEF.confirmedRules[0],id:"r1"}]})(a,p);
  if (p.threadId === "t1" && a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
  if (p.threadId === "t1" && a.endsWith("brief:get")) {
    return { ok: true, brief: { ...BRIEF, confirmedRules: [{ ...BRIEF.confirmedRules[0], id: "r1" }] }, markdown: BRIEF_MARKDOWN };
  }
  return defaultRpc(a, p);
}

const w6bWrites = h => h.calls.filter(c => /^companion:(ledger:(confirm|forget)|strategy:apply|brief:(promote|dismiss))$/.test(c.action));
for (const [view, action] of [
  ["steward", "dismiss-rule"], ["steward", "add-rule"],
  ["remote", "dismiss-rule"], ["remote", "add-rule"],
]) {
  test(`Wave6B R3: stale ${view} ${action} refuses every write and reloads the live thread before route`, async () => {
    const h = await mounted(w6bScopeRpc);
    h.mountComposer(); openBubble(h); await sleep();
    if (view === "inline") {
      setBubbleInput(h, "绝不推倒老库"); bubbleAction(h, "bubble-ask"); await sleep(80);
      excludes(bubble(h).innerHTML, "t3-comp-mem-strip");
      bubbleAction(h, "view-steward"); await sleep();
    } else {
      bubbleAction(h, "view-steward"); await sleep();
      includes(bubble(h).innerHTML, 'data-rule-id="r1"');
    }
    includes(bubble(h).innerHTML, 'data-rule-id="r1"'); eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin retired"); eq(bubble(h).querySelector('[data-bubble-action="steward-forget-claim"]'), null, "forget retired");
    if (action === "add-rule") {
      const target = bubble(h).querySelector('[data-steward-rule-input="true"]');
      target.value = "线程 A 未保存的红线"; bubble(h).dispatch("input", { target });
    }
    w6bMoveSilently(h, view === "remote");
    bubbleAction(h, "steward-" + action); await sleep(40);
    deep(w6bWrites(h), []);
    ok(rpcCalls(h, "ledger:list").some(p => p.threadId === "t-other"), "refresh missing for t-other");
  });
}

test("Wave6B R3: late load keeps its request scope even when live context changed before response", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => a.endsWith("ledger:list") && p.threadId === "t1"
    ? gate.promise.then(() => w6bScopeRpc(a, p)) : w6bScopeRpc(a, p));
  w6bMoveSilently(h); gate.resolve(); await sleep();
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, 'data-rule-id="r1"');
  const del = bubble(h).querySelector('[data-bubble-action="steward-dismiss-rule"]'); ok(del, "dismiss button present");
  bubble(h).dispatch("click", { target: del }); await sleep(40);
  deep(w6bWrites(h), []);
  ok(rpcCalls(h, "ledger:list").some(p => p.threadId === "t-other"));
});

test("Wave6B R3: unrecognized rule ids never write within a matching scope; pin/forget retired", async () => {
  const h = await mounted(w6bScopeRpc);
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  for (const action of ["dismiss-rule"]) {
    const target = bubble(h).querySelector(`[data-bubble-action="steward-${action}"]`);
    ok(target, "dismiss button present");
    target.setAttribute("data-rule-id", "unknown");
    bubble(h).dispatch("click", { target }); await sleep();
    deep(w6bWrites(h), []);
  }
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin-claim retired");
  eq(bubble(h).querySelector('[data-bubble-action="steward-forget-claim"]'), null, "forget-claim retired");
});

test("Wave6B R3: switching mid-add drops the late conflict response without toast or retry write", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => a.endsWith("strategy:apply") ? gate.promise : w6bScopeRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "切换中途加红线"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep();
  const [first] = rpcCalls(h, "strategy:apply");
  deep([first.threadId, first.item.text, first.baseRevision], ["t1", "切换中途加红线", 2]);
  w6bMoveSilently(h); gate.resolve({ ok: false, code: "REVISION_CONFLICT" }); await sleep(60);
  eq(w6bWrites(h).length, 1);
  ok(!h.toasts.some(t => t.includes("已记入")));
});

test("Wave6B R3: no loaded scope blocks add-rule without losing the same-thread draft", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? gate.promise.then(() => w6bScopeRpc(a, p)) : w6bScopeRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const target = bubble(h).querySelector('[data-steward-rule-input="true"]');
  target.value = "尚未加载时的草稿"; bubble(h).dispatch("input", { target });
  submitBubble(h, target); await sleep();
  gate.resolve(); await sleep(40);
  deep(w6bWrites(h), []);
  eq(bubble(h).querySelector('[data-steward-rule-input="true"]').value, "尚未加载时的草稿");
  bubbleAction(h, "steward-add-rule"); await sleep();
  eq(rpcCalls(h, "strategy:apply").length, 1);
});

test("Wave6B R3: add-rule REVISION_CONFLICT reloads the strategy card and never retries the write", async () => {
  let conflict = false; let strategyGets = 0;
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:apply")) { conflict = true; return { ok: false, code: "REVISION_CONFLICT" }; }
    if (a.endsWith("strategy:get")) { strategyGets++; return w6bScopeRpc(a, p); }
    return w6bScopeRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const getsBefore = strategyGets;
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "冲突后不重试"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(80);
  ok(conflict);
  ok(strategyGets > getsBefore, "REVISION_CONFLICT must reload strategy:get");
  eq(w6bWrites(h).length, 1);
  eq(bubble(h).querySelector('[data-steward-rule-input="true"]')?.value, "冲突后不重试", "draft survives the conflict");
});

// ---- Wave 7B: right-side floating default, CEO plain language, persisted chat history ----
const W7B_DUAL_DRAFT = "【大白话目标（可直接改）】让小窗默认靠右停好\n【给主 AI 的工程细节】fn main() { /* 工程细节XYZ */ }";
const W7B_HISTORY_DRAFT = "【大白话目标（可直接改）】把报表导出来\n【给执行 AI 的技术明细】SELECT * FROM reports /* 明细ABC */";
const W7B_T1_TURNS = [
  { id: 1, threadId: "t1", role: "user", text: "第一句历史问题", createdAtMs: 1700000000000 },
  { id: 2, threadId: "t1", role: "assistant", text: "历史答复一", draftPrompt: W7B_HISTORY_DRAFT, verdict: "missing_items", decisionKind: "fix_gap", refs: [], createdAtMs: 1700000060000 },
];
const W7B_T2_TURNS = [
  { id: 3, threadId: "t2", role: "user", text: "新线程历史问题", createdAtMs: 1700000120000 },
  { id: 4, threadId: "t2", role: "assistant", text: "新线程历史答复", draftPrompt: null, verdict: "complete", decisionKind: "ready_to_close", refs: [], createdAtMs: 1700000180000 },
];
function w7bChatRpc(a, p) {
  if (a.endsWith("chat:history")) {
    if (p.allThreads === true) return { ok: true, turns: [...W7B_T1_TURNS, ...W7B_T2_TURNS], total: 4 };
    const turns = p.threadId === "t2" ? W7B_T2_TURNS : p.threadId === "t1" ? W7B_T1_TURNS : [];
    return { ok: true, turns, total: turns.length };
  }
  if (a.endsWith("chat:clear")) return { ok: true, cleared: 2 };
  return defaultRpc(a, p);
}

test("Wave7B-1: default open is right floating window; toggle-dock flips sidechat and back", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root); ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));
  const css = h.styles.join("\n");
  includes(css,
    ".t3-comp-bubble.is-floating{position:fixed;right:16px;bottom:88px;width:400px",
    "max-height:min(560px,calc(100vh - 150px))",
    ".t3-comp-bubble.is-floating::after{display:none}",
    ".t3-comp-bubble.is-floating .t3-comp-resize-handle{display:block}");
  syntheticAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-sidechat")); ok(!root.classList.contains("is-floating"));
  syntheticAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));
  h.instance.dispose();
});

test("Wave7B-2: CEO plain language, no Git jargon, single plain draft filled", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  includes(bubble(h).innerHTML, "技术总监 · 随时汇报", "问进度", "查更好方案", "查漏防偏");
  excludes(bubble(h).innerHTML, "老板好，今天先看哪块？", "我是你的技术总裁。随时问我团队在忙啥、有没有跑偏，或直接说说你的新想法",
    "✦ 团队现在忙到哪一步了？有没有跑偏", "☰ 帮我核对一下：刚才有没有漏掉什么", "↺ 盘点项目进度，给我下一步建议");
  excludes(bubble(h).innerHTML, "t3-comp-quick-settings", "自动盯进度", "每20轮自动复盘项目", "智能大脑", "模型版本", "思考深度", "更多安全与规则设置 →");
  excludes(bubble(h).innerHTML, "自动监工", "自动请外援", "高级脱敏与外援阈值");
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "🔒 小人独立记忆 · 主会话默认 0 可见", "当前有 3 处改动待验收", "计划推进：已完成 2/5 步", "已自动核对 0 轮"); excludes(bubble(h).innerHTML, "项目总管待命中");
  excludes(bubble(h).innerHTML, "提交：", "abc123");
  h.instance.dispose();

  const h2 = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: W7B_DUAL_DRAFT } }, revision: 3, rounds: 1 }
    : defaultRpc(a, p));
  const comp = h2.mountComposer(); openBubble(h2); await sleep();
  setBubbleInput(h2, "帮我看看小窗");
  bubbleAction(h2, "bubble-ask"); await sleep(60);
  const html = bubble(h2).innerHTML;
  const chatPane = bubble(h2).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h2).querySelector(".t3-comp-pane-tray");
  ok(chatPane && trayPane, "split chat and tray panes rendered");
  excludes(chatPane.innerHTML, "t3-comp-draft-strip", "t3-comp-turn-fill-arrow", "给主 AI 的草稿", "填入主框");
  includes(trayPane.innerHTML, "t3-comp-draft-strip", "给主 AI 的草稿", 'data-bubble-action="history-fill-draft"', ">填入主框</button>", '<pre class="t3-comp-bubble-draft">让小窗默认靠右停好</pre>');
  eq(bubble(h2).querySelectorAll(".t3-comp-turn-fill-arrow").length, 0, "no inline fill arrows in V5 split chat");
  ok(trayPane.querySelectorAll(".t3-comp-draft-card-btn").some((b) => b.getAttribute("data-bubble-action") === "history-fill-draft"), "compact draft card fill button rendered in tray");
  excludes(html, "【大白话目标（可直接改）】", "【给主 AI 的工程细节】", "展开给执行 AI 看的技术明细", "工程细节XYZ", '<details class="t3-comp-details">');
  eq(trayPane.querySelector('[data-bubble-action="primary"]'), null, "no duplicate primary button when history draft strip matches");
  bubble(h2).dispatch("click", { target: trayPane.querySelector('[data-bubble-action="history-fill-draft"]') }); await sleep();
  eq(comp.calls.dispatch.at(-1).text, "让小窗默认靠右停好", "fill must insert only the plain draft");
  excludes(h2.copied.join("\n"), "工程细节XYZ", "【给主 AI 的工程细节】");
  h2.instance.dispose();
});

test("Wave7B-3: persisted thread history restores on open, fill + clear, silent switch never clears", async () => {
  const h = await mounted(w7bChatRpc);
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "第一句历史问题", "历史答复一", 'data-bubble-action="chat-clear"', "清屏", "t3-comp-chat-time");
  excludes(bubble(h).innerHTML, "问进度");
  eq(rpcCalls(h, "chat:history")[0].limit, 40);
  const fillBtn = bubble(h).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn); eq(fillBtn.getAttribute("data-turn-index"), "1");
  bubble(h).dispatch("click", { target: fillBtn }); await sleep(60);
  eq(comp.calls.dispatch.at(-1).text, "把报表导出来", "history fill must insert only the plain draft");
  includes(bubble(h).innerHTML, "把报表导出来");
  excludes(bubble(h).innerHTML, "明细ABC", '<details class="t3-comp-details">');
  local(h, "t2"); await sleep(60);
  ensureBubbleOpen(h); await sleep(60);
  includes(bubble(h).innerHTML, "新线程历史问题", "新线程历史答复");
  ok(rpcCalls(h, "chat:history").some(p => p.threadId === "t2" && p.allThreads === true), "local history requests project-wide allThreads");
  bubbleAction(h, "chat-clear"); await sleep(60);
  eq(rpcCalls(h, "chat:clear").length, 1); eq(rpcCalls(h, "chat:clear")[0].threadId, "t2"); eq(rpcCalls(h, "chat:clear")[0].allThreads, true);
  includes(bubble(h).innerHTML, "问进度");
  excludes(bubble(h).innerHTML, "新线程历史问题");
  ok(h.toasts.some(t => t.includes("已开启新话题")), "clear toast mentions project memory kept");
  h.instance.dispose();

  const h2 = await mounted(w7bChatRpc);
  h2.mountComposer(); openBubble(h2); await sleep(60);
  includes(bubble(h2).innerHTML, "第一句历史问题");
  w6bMoveSilently(h2);
  bubbleAction(h2, "chat-clear"); await sleep(60);
  eq(rpcCalls(h2, "chat:clear").length, 0, "silent thread move must never clear the wrong thread");
  h2.instance.dispose();
});

test("Wave7B-4: steward project history loads all threads locally; remote never shows or calls it", async () => {
  const h = await mounted(w7bChatRpc);
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep();
  const pageSlot = bubble(h).querySelector(".t3-comp-page-slot");
  ok(pageSlot, "pageSlot must exist");
  includes(pageSlot.innerHTML, "t3-comp-memory-book", "📜 项目近期沟通记录", 'data-bubble-action="steward-load-project-chat"', "查看历史沟通记录");
  excludes(pageSlot.innerHTML, "新线程历史答复");
  bubbleAction(h, "steward-load-project-chat"); await sleep(60);
  ok(rpcCalls(h, "chat:history").some(p => p.allThreads === true && p.limit === 30), "project load must request allThreads limit 30");
  includes(pageSlot.innerHTML, "第一句历史问题", "新线程历史问题", "新线程历史答复");
  h.instance.dispose();

  const hr = await mounted(w7bChatRpc);
  hr.hooks.readRemoteProjection = () => fakeRemotePayload();
  const remoteHistBefore = rpcCalls(hr, "chat:history").length;
  switchContext(hr, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep(80);
  hr.mountComposer(); openBubble(hr); await sleep(60);
  bubbleAction(hr, "view-steward"); await sleep();
  excludes(bubble(hr).innerHTML, "查看历史沟通记录", "📜 项目近期沟通记录");
  eq(bubble(hr).querySelector('[data-bubble-action="steward-load-project-chat"]'), null);
  const remoteHist = rpcCalls(hr, "chat:history").slice(remoteHistBefore);
  ok(remoteHist.length >= 1 && remoteHist.every(p => p.allThreads !== true), "remote must never call allThreads history");
  hr.instance.dispose();
});

// ---- Wave 7B R2: Astra xhigh P1-01..P1-05 + NOTE (red-first counterexamples) ----
const W7B_R2_B_DRAFT = "建议B草稿：补齐导出自测并贴结果";
const W7B_R2_B_FINAL = { type: "Final", verdict: "missing_items", text: "建议B答复文本", refs: [], primary_action: { draft_prompt: W7B_R2_B_DRAFT } };
function w7bR2Rpc(a, p) {
  if (a.endsWith(":analyze")) return { ok: true, analysis: W7B_R2_B_FINAL, revision: 3, rounds: 1 };
  return w7bChatRpc(a, p);
}

test("Wave7B R2 P1-01: silent thread switch blocks analyze/rewrite RPC (local + remote)", async () => {
  const h = await mounted(w7bR2Rpc);
  h.mountComposer(); openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "历史答复一");
  w6bMoveSilently(h);
  setBubbleInput(h, "切线程后不该发出去的问题");
  bubbleAction(h, "bubble-ask"); await sleep(100);
  eq(rpcCalls(h, "analyze").length, 0, "silent switch: analyze must stay at 0 RPC (local)");
  ok(rpcCalls(h, "chat:history").some(p => p.threadId === "t-other"), "abort must reload the live thread");
  h.instance.dispose();

  const hr = await mounted(w7bR2Rpc);
  hr.mountComposer(); openBubble(hr); await sleep(60);
  includes(bubble(hr).innerHTML, "历史答复一");
  w6bMoveSilently(hr, true);
  setBubbleInput(hr, "远端切线程后不该发");
  bubbleAction(hr, "bubble-ask"); await sleep(150);
  eq(rpcCalls(hr, "analyze").length, 0, "silent switch: analyze must stay at 0 RPC (remote)");
  hr.instance.dispose();
});

test("Wave7B R2 P1-02: silent thread switch blocks history-fill-draft writes (local + remote)", async () => {
  const h = await mounted(w7bChatRpc);
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  const fillBtn = bubble(h).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn); ok(fillBtn.getAttribute("data-history-gen"), "history fill button must carry a render generation");
  eq(fillBtn.getAttribute("data-turn-id"), "2", "history fill button must carry the turn id");
  w6bMoveSilently(h);
  const before = comp.calls.dispatch.length;
  bubble(h).dispatch("click", { target: fillBtn }); await sleep(60);
  eq(comp.calls.dispatch.length, before, "stale history button must never write into the new composer (local)");
  h.instance.dispose();

  const hr = await mounted(w7bChatRpc);
  const compR = hr.mountComposer(); openBubble(hr); await sleep(60);
  const fillBtnR = bubble(hr).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtnR);
  w6bMoveSilently(hr, true);
  const beforeR = compR.calls.dispatch.length;
  bubble(hr).dispatch("click", { target: fillBtnR }); await sleep(80);
  eq(compR.calls.dispatch.length, beforeR, "stale history button must never write into the new composer (remote)");
  hr.instance.dispose();
});

test("Wave7B R2 P1-03: history fill A never hijacks the primary button (still fills/copies B)", async () => {
  const h = await mounted(w7bR2Rpc);
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  setBubbleInput(h, "看看项目进度");
  bubbleAction(h, "bubble-ask"); await sleep(80);
  includes(bubble(h).innerHTML, "建议B答复文本");
  const fillBtnA = bubble(h).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtnA); eq(fillBtnA.getAttribute("data-turn-index"), "1", "first history fill button is draft A");
  bubble(h).dispatch("click", { target: fillBtnA }); await sleep(60);
  eq(comp.calls.dispatch.at(-1)?.text, "把报表导出来", "history fill A itself must fill only the plain draft A");
  eq(bubble(h).querySelector('[data-bubble-action="primary"]'), null, "no duplicate primary button when suggestion B is already in history draft tray");
  const fillBtns = bubble(h).querySelectorAll('[data-bubble-action="history-fill-draft"]');
  ok(fillBtns.length >= 2, "both draft A and draft B history fill buttons present");
  bubble(h).dispatch("click", { target: fillBtns.at(-1) }); await sleep(60);
  const lastFill = comp.calls.dispatch.at(-1)?.text;
  ok(lastFill === W7B_R2_B_DRAFT || h.copied.includes(W7B_R2_B_DRAFT),
    "primary must still fill/copy suggestion B after history fill A, lastFill=" + JSON.stringify(lastFill) + " copied=" + JSON.stringify(h.copied));
  excludes(h.copied.join("\n"), "把报表导出来", "明细ABC");
  h.instance.dispose();
});

test("Wave7B R2 P1-04: clear invalidates project cache + ghost, delayed copy never resurrects, refresh stays", async () => {
  const h = await mounted(w7bR2Rpc);
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-load-project-chat"); await sleep(60);
  includes(bubble(h).innerHTML, "第一句历史问题", "新线程历史问题");
  ok(bubble(h).querySelector('[data-bubble-action="steward-load-project-chat"]'), "refresh button must stay visible after project history loaded");
  bubbleAction(h, "view-chat"); await sleep();
  setBubbleInput(h, "再看一眼进度");
  bubbleAction(h, "bubble-ask"); await sleep(80);
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "ghost suggestion should be showing before clear");
  bubbleAction(h, "chat-clear"); await sleep(80);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "clear must remove the Tab ghost suggestion");
  eq(bubble(h).querySelector('[data-bubble-action="primary"]'), null, "clear must reset to no-draft welcome (no primary)");
  bubbleAction(h, "view-steward"); await sleep();
  excludes(bubble(h).innerHTML, "第一句历史问题", "新线程历史答复");
  ok(bubble(h).querySelector('[data-bubble-action="steward-load-project-chat"]'), "refresh button must return after cache invalidation");
  h.instance.dispose();

  const h2 = await mounted(w7bChatRpc);
  const comp2 = h2.mountComposer({ editorOpts: { text: "已有内容XYZ" } });
  openBubble(h2); await sleep(60);
  const gate = deferred(); const copiedGated = [];
  h2.ctx.copyText = async (t) => { copiedGated.push(t); await gate.promise; };
  const fillBtn2 = bubble(h2).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn2);
  bubble(h2).dispatch("click", { target: fillBtn2 }); await sleep(40);
  eq(copiedGated.length, 1, "non-empty composer must fall back to gated clipboard copy");
  bubbleAction(h2, "chat-clear"); await sleep(80);
  gate.resolve(); await sleep(80);
  excludes(bubble(h2).innerHTML, "草稿预览如下", "历史答复一");
  eq(comp2.calls.dispatch.length, 0, "delayed copy must never resurrect the cleared draft into the composer");
  h2.instance.dispose();
});

const w7bR2AutopilotHarness = async () => {
  let seq = 10;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) { await sleep(5); return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "托管草稿请发送", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null }, executionDraft: FILL_TEMPLATE, revision: 3, rounds: 1 };
    if (a.endsWith("chat:history")) {
      if (p.allThreads === true) return { ok: true, turns: [...W7B_T1_TURNS, ...W7B_T2_TURNS], total: 4 };
      const turns = p.threadId === "t1" ? W7B_T1_TURNS : [];
      return { ok: true, turns, total: turns.length };
    }
    if (a.endsWith("chat:clear")) return { ok: true, cleared: 2 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0, stop: 0 };
  const stopBtn = h.document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h);
  return { h, m, clicks, sendBtn };
};
async function w7bR2WaitAutopilot(h) {
  for (let i = 0; i < 25; i++) { if (bubble(h).innerHTML.includes("立即暂停")) return; await sleep(100); }
  ok(false, "autopilot countdown bar never appeared");
}

test("Wave7B R2 P1-05: history-fill and chat-clear cancel pending autopilot (0 auto-send)", { timeout: 30000 }, async () => {
  const a = await w7bR2AutopilotHarness();
  await w7bR2WaitAutopilot(a.h);
  const fillBtn = bubble(a.h).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn, "history fill button must exist during autopilot countdown");
  bubble(a.h).dispatch("click", { target: fillBtn }); await sleep(150);
  excludes(bubble(a.h).innerHTML, "后自动发送给主 AI");
  await sleep(3600);
  eq(a.clicks.send, 0, "history fill must cancel the pending autopilot send");
  a.h.instance.dispose();

  const b = await w7bR2AutopilotHarness();
  await w7bR2WaitAutopilot(b.h);
  bubbleAction(b.h, "chat-clear"); await sleep(150);
  excludes(bubble(b.h).innerHTML, "后自动发送给主 AI");
  eq(rpcCalls(b.h, "chat:clear").length, 1, "valid chat-clear must still clear the thread");
  await sleep(3600);
  eq(b.clicks.send, 0, "chat-clear must cancel the pending autopilot send");
  b.h.instance.dispose();
});

test("Wave7B R2 NOTE: in-flight manual analyze + concurrent loadThread never duplicates the new Q&A", async () => {
  const gate = deferred();
  let includeNew = false;
  const NEW_U = { id: 90, threadId: "t1", role: "user", text: "并发新问题XYZ", createdAtMs: 1700001000000 };
  const NEW_A = { id: 91, threadId: "t1", role: "assistant", text: "并发答复唯一文本", draftPrompt: null, verdict: "complete", decisionKind: "ready_to_close", refs: [], createdAtMs: 1700001060000 };
  const h = await mounted((a, p) => {
    if (a.endsWith(":analyze")) return gate.promise.then(() => ({ ok: true, analysis: { type: "Final", verdict: "complete", text: "并发答复唯一文本", refs: [], primary_action: { draft_prompt: "" } }, revision: 3, rounds: 1 }));
    if (a.endsWith("chat:history")) {
      if (p.allThreads === true) return { ok: true, turns: [...W7B_T1_TURNS, ...W7B_T2_TURNS], total: 4 };
      const base = p.threadId === "t1" ? W7B_T1_TURNS : [];
      const turns = includeNew && p.threadId === "t1" ? [...base, NEW_U, NEW_A] : base;
      return { ok: true, turns, total: turns.length };
    }
    return w7bChatRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "历史答复一");
  setBubbleInput(h, "并发新问题XYZ");
  bubbleAction(h, "bubble-ask");
  for (let i = 0; i < 30 && rpcCalls(h, "analyze").length === 0; i++) await sleep(10);
  eq(rpcCalls(h, "analyze").length, 1, "manual analyze must be in flight");
  includeNew = true;
  click(h, "refresh"); await sleep(100);
  gate.resolve(); await sleep(120);
  const html = bubble(h).innerHTML;
  eq(html.split("并发答复唯一文本").length - 1, 1, "new answer must appear exactly once, html tail: " + html.slice(-600));
  h.instance.dispose();
});

// Wave 7B R3 P1-06: drain the mock RPC microtasks without releasing gated writes.
const w7bR3Flush = () => new Promise(resolve => setImmediate(resolve));
async function w7bR3Ask(h, text) {
  setBubbleInput(h, text);
  bubbleAction(h, "bubble-ask");
  await w7bR3Flush();
}

test("Wave7B R3 P1-06: B restores history before A's pending analysis settles", async t => {
  const a = deferred();
  const h = await mounted((action, p) => action.endsWith(":analyze") ? a.promise : w7bChatRpc(action, p));
  t.after(() => { a.resolve(); h.instance.dispose(); });
  h.mountComposer(); openBubble(h);
  await w7bR3Ask(h, "旧线程待回答");
  eq(rpcCalls(h, "analyze")[0]?.threadId, "t1");
  local(h, "t2"); await w7bR3Flush();
  ensureBubbleOpen(h); await w7bR3Flush();
  ok(rpcCalls(h, "chat:history").some(p => p.threadId === "t2" && p.allThreads === true));
  includes(bubble(h).innerHTML, "新线程历史问题", "新线程历史答复");
  a.resolve(w7bR2Rpc("companion:analyze", {})); await w7bR3Flush();
  includes(bubble(h).innerHTML, "新线程历史答复");
  excludes(bubble(h).innerHTML, W7B_R2_B_FINAL.text);
});

for (const switchThread of [true, false]) {
  const scenario = switchThread ? "A rejects during B's analysis" : "two manual writes queue in one epoch";
  test("Wave7B R3 P1-06: refresh respects the remaining write when " + scenario, async t => {
    const first = deferred(), second = deferred();
    const threadId = switchThread ? "t2" : "t1";
    const question = "本轮并发问题", answer = "本轮唯一答复";
    const base = switchThread ? W7B_T2_TURNS : W7B_T1_TURNS;
    const turns = [...base, { ...base[0], id: 80, text: question }, { ...base[1], id: 81, text: answer }];
    let writes = 0, refreshes = 0;
    const h = await mounted((action, p) => {
      if (action.endsWith(":analyze")) return ++writes === 1 ? first.promise : second.promise;
      if (action.endsWith("chat:history") && p.threadId === threadId && writes === 2) {
        refreshes++;
        return { ok: true, turns, total: turns.length };
      }
      return w7bChatRpc(action, p);
    });
    t.after(() => { first.resolve(); second.resolve(); h.instance.dispose(); });
    h.mountComposer(); openBubble(h);
    await w7bR3Ask(h, "第一笔挂起");
    eq(writes, 1);
    if (switchThread) {
      local(h, threadId); await w7bR3Flush();
      ensureBubbleOpen(h); await w7bR3Flush();
    } else {
      bubbleAction(h, "bubble-cancel"); await w7bR3Flush();
    }
    await w7bR3Ask(h, question);
    eq(writes, switchThread ? 2 : 1, "only same-scope writes should serialize");
    first.reject(new Error("cancelled first write")); await w7bR3Flush();
    eq(rpcCalls(h, "analyze")[1]?.threadId, threadId);
    click(h, "refresh"); await w7bR3Flush();
    eq(refreshes, 1);
    excludes(bubble(h).innerHTML, answer);
    second.resolve({ ok: true, analysis: { ...W7B_R2_B_FINAL, text: answer }, revision: 3, rounds: 1 });
    await w7bR3Flush();
    eq(bubble(h).innerHTML.split(answer).length - 1, 1, "refresh must not duplicate the pending answer");
    turns.push({ ...base[0], id: 82, text: "写入结束后可刷新" });
    click(h, "refresh"); await w7bR3Flush();
    includes(bubble(h).innerHTML, "写入结束后可刷新");
  });
}

// Wave8 QA regressions: evidence preview must not leak across view switches;
// steward writes must preempt a hanging automatic analyze (cancel first),
// but must never cancel the decoupled automatic advisor.
test("Wave8: evidence preview clears on view switch so welcome is not blocked", async () => {
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); } await sleep(180);
  includes(bubble(h).innerHTML, "原话", "在这里");
  bubbleAction(h, "view-chat"); await sleep();
  excludes(bubble(h).innerHTML, "在这里");
  includes(bubble(h).innerHTML, "问进度", 'data-bubble-action="starter-progress"', 'data-bubble-action="starter-check"', 'data-bubble-action="starter-scout"');
  bubbleAction(h, "view-steward"); await sleep();
  { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); } await sleep(180);
  includes(bubble(h).innerHTML, "在这里");
  syntheticAction(h,"toggle-memory-book"); await sleep();
  excludes(bubble(h).innerHTML, "在这里");
  includes(bubble(h).innerHTML, "问进度", 'data-bubble-action="starter-progress"', 'data-bubble-action="starter-check"', 'data-bubble-action="starter-scout"');
  h.instance.dispose();
});

test("Wave8: steward writes preempt hanging automatic analyze (cancel before write)", { timeout: 30000 }, async () => {
  const waitFor = async (fn) => { for (let i = 0; i < 50; i++) { if (fn()) return true; await sleep(20); } return fn(); };
  const mkAnalyzeHanging = async (withClaim) => {
    const analyzeGate = deferred(), cancelGate = deferred();
    const h = await mounted(async (a, p) => {
      if (a.endsWith("config:get")) return l2DirectorConfig();
      if (a.endsWith("thread:state")) return { ...defaultRpc(a,p), ...candidate(10) };
      if (a.endsWith(":analyze") && p.automatic) await analyzeGate.promise;
      if (a.endsWith(":cancel")) await cancelGate.promise;
      if (a.endsWith("ledger:list") && withClaim) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
      return w7bChatRpc(a, p);
    });
    ok(await waitFor(() => rpcCalls(h, "analyze").some((p) => p.automatic === true)), "automatic analyze must be hanging");
    h.mountComposer(); openBubble(h); await sleep(30);
    return { h, analyzeGate, cancelGate };
  };
  {
    const { h, analyzeGate, cancelGate } = await mkAnalyzeHanging(false);
    const cancelBefore = rpcCalls(h, "cancel").length, clearBefore = rpcCalls(h, "chat:clear").length;
    bubbleAction(h, "chat-clear"); await sleep(60);
    eq(rpcCalls(h, "cancel").length, cancelBefore + 1, "chat-clear must first cancel hanging auto analyze");
    eq(rpcCalls(h, "chat:clear").length, clearBefore, "chat:clear must wait for the cancel barrier");
    cancelGate.resolve(); await sleep(150);
    eq(rpcCalls(h, "chat:clear").length, clearBefore + 1, "chat:clear must run after cancel completes");
    const actions = h.calls.map((c) => c.action);
    ok(actions.lastIndexOf("companion:cancel") < actions.lastIndexOf("companion:chat:clear"), "order must be cancel -> chat:clear");
    excludes(bubble(h).innerHTML, "小助手暂时连不上", "小助手思考超时了");
    analyzeGate.resolve(); await sleep(30); h.instance.dispose();
  }
  {
    const { h, analyzeGate, cancelGate } = await mkAnalyzeHanging(true);
    bubbleAction(h, "view-steward"); await sleep();
    const cancelBefore = rpcCalls(h, "cancel").length, applyBefore = rpcCalls(h, "strategy:apply").length;
    const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
    inp.value = "取消屏障后写入"; bubble(h).dispatch("input", { target: inp });
    bubbleAction(h, "steward-add-rule"); await sleep(60);
    eq(rpcCalls(h, "cancel").length, cancelBefore + 1, "add-rule must first cancel hanging auto analyze");
    eq(rpcCalls(h, "strategy:apply").length, applyBefore, "strategy:apply must wait for the cancel barrier");
    cancelGate.resolve(); await sleep(200);
    eq(rpcCalls(h, "strategy:apply").length, applyBefore + 1, "add-rule must write after cancel completes");
    const actions = h.calls.map((c) => c.action);
    ok(actions.lastIndexOf("companion:cancel") < actions.lastIndexOf("companion:strategy:apply"), "order must be cancel -> strategy:apply");
    excludes(bubble(h).innerHTML, "小助手暂时连不上", "小助手思考超时了");
    analyzeGate.resolve(); await sleep(30); h.instance.dispose();
  }
  // Retired: the decoupled automatic-advisor scenario cannot exist anymore —
  // the radar is gone and a manual advisor holds manualBusy, so chat-clear
  // correctly yields to it instead of running concurrently.
});

// Wave8 R2 regressions (R1 blind review P1-1/P1-2/P2): chat-clear must cancel
// the pending autopilot synchronously before awaiting the cancel barrier; a
// late evidence read must not cover the welcome view after a view switch;
// a preempted automatic analyze's late DEADLINE_EXCEEDED must stay silent.
test("Wave8 R2 P1-1: chat-clear cancels pending autopilot before the cancel barrier (0 auto-send while cancel hangs)", { timeout: 30000 }, async () => {
  const waitFor = async (fn) => { for (let i = 0; i < 100; i++) { if (fn()) return true; await sleep(20); } return fn(); };
  const analyzeGate = deferred(), cancelGate = deferred();
  let seq = 10, autoAnalyzes = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze") && p.automatic) { autoAnalyzes += 1; if (autoAnalyzes >= 2) await analyzeGate.promise; }
    if (a.endsWith(":cancel")) await cancelGate.promise;
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "托管草稿请发送", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null }, executionDraft: FILL_TEMPLATE, revision: 3, rounds: 1 };
    if (a.endsWith("chat:history")) {
      if (p.allThreads === true) return { ok: true, turns: [...W7B_T1_TURNS, ...W7B_T2_TURNS], total: 4 };
      const turns = p.threadId === "t1" ? W7B_T1_TURNS : [];
      return { ok: true, turns, total: turns.length };
    }
    if (a.endsWith("chat:clear")) return { ok: true, cleared: 2 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0, stop: 0 };
  const stopBtn = h.document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h);
  ok(await waitFor(() => bubble(h).innerHTML.includes("立即暂停")), "autopilot countdown must be pending");
  seq = 11; click(h, "refresh");
  ok(await waitFor(() => autoAnalyzes >= 2), "second automatic analyze must be hanging");
  const cancelBefore = rpcCalls(h, "cancel").length;
  bubbleAction(h, "chat-clear"); await sleep(60);
  eq(rpcCalls(h, "cancel").length, cancelBefore + 1, "chat-clear must start cancelling the hanging auto analyze");
  await sleep(4000); // countdown reaches 0 while the cancel barrier is still held
  eq(clicks.send, 0, "chat-clear must cancel the pending autopilot send before awaiting cancel");
  cancelGate.resolve(); analyzeGate.resolve(); await sleep(150);
  h.instance.dispose();
});

test("Wave8 R2 P1-2: late evidence read after view-chat switch must not cover welcome and must unlock", async () => {
  const evidenceGate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("evidence:read")) { await evidenceGate.promise; return defaultRpc(a, p); }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); }
  for (let i = 0; i < 50 && rpcCalls(h, "evidence:read").length === 0; i++) await sleep(20);
  eq(rpcCalls(h, "evidence:read").length, 1, "evidence read must be in flight");
  bubbleAction(h, "view-chat"); await sleep();
  includes(bubble(h).innerHTML, "问进度");
  evidenceGate.resolve(); await sleep(180);
  includes(bubble(h).innerHTML, "问进度", 'data-bubble-action="starter-progress"');
  excludes(bubble(h).innerHTML, "在这里");
  bubbleAction(h, "view-steward"); await sleep();
  const addBtn = bubble(h).querySelector('[data-bubble-action="steward-add-rule"]');
  ok(addBtn && addBtn.getAttribute("disabled") === null, "evidence busy must be released after the late return");
  { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); } await sleep(180);
  includes(bubble(h).innerHTML, "原话", "在这里");
  h.instance.dispose();
});

test("Wave8 R2 P2: preempted auto analyze late DEADLINE_EXCEEDED stays silent after add-rule success", { timeout: 30000 }, async () => {
  const waitFor = async (fn) => { for (let i = 0; i < 100; i++) { if (fn()) return true; await sleep(20); } return fn(); };
  const analyzeGate = deferred(), cancelGate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith("config:get")) return l2DirectorConfig();
    if (a.endsWith("thread:state")) return { ...defaultRpc(a,p), ...candidate(10) };
    if (a.endsWith(":analyze") && p.automatic) { await analyzeGate.promise; return { ok: false, code: "DEADLINE_EXCEEDED", error: "raw-timeout" }; }
    if (a.endsWith(":cancel")) await cancelGate.promise;
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    return w7bChatRpc(a, p);
  });
  ok(await waitFor(() => rpcCalls(h, "analyze").some((p) => p.automatic === true)), "automatic analyze must be hanging");
  h.mountComposer(); openBubble(h); await sleep(30);
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "屏障后加红线"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(60);
  cancelGate.resolve();
  ok(await waitFor(() => h.toasts.some((t) => t.includes("已记入跨会话项目红线"))), "add-rule must succeed after cancel");
  analyzeGate.resolve(); await sleep(180);
  excludes(bubble(h).innerHTML, "小助手思考超时了", "小助手暂时连不上", "raw-timeout");
  ok(h.toasts.some((t) => t.includes("已记入跨会话项目红线")), "late error must not overwrite add-rule success");
  h.instance.dispose();
});

// GhostBeta regressions: T3 Beta grid sibling placeholder, padding alignment,
// and plain-only ghost line (Wave 10 Scheme A: no restore revival).
test("GhostBeta-1: Beta grid sibling placeholder hidden under ghost and restored on Tab/clear; padding aligns ghost", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const { editorEl, shell } = m;
  editorEl.setAttribute("aria-placeholder", "想问什么都可以。@ 引用文件，$ 使用技能，/ 输入命令");
  editorEl._rect = { width: 600, height: 40, top: 102, right: 900, bottom: 142, left: 304, x: 304, y: 102 };
  shell._rect = { width: 600, height: 80, top: 100, right: 900, bottom: 180, left: 300, x: 300, y: 100 };
  const sibling = h.document.createElement("div");
  sibling.className = "pointer-events-none relative col-start-1 row-start-1 text-start leading-relaxed";
  sibling.textContent = "想问什么都可以。@ 引用文件，$ 使用技能，/ 输入命令";
  h.document.body.appendChild(sibling);
  const fills = [];
  h.window.getComputedStyle = (el) => el === editorEl
    ? { paddingLeft: "4px", paddingTop: "2px", font: "", lineHeight: "", color: "", position: "" }
    : { paddingLeft: "0px", paddingTop: "0px", pointerEvents: el === sibling ? "none" : "", position: "" };
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document,
    window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  eq(ctrl.show("让它把那两处老按钮补齐并自测", { sequence: 41 }), true);
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost);
  eq(sibling.style.visibility, "hidden", "Beta grid sibling placeholder must hide under ghost");
  eq(ghost.style.left, "8px", "ghost left must include editor paddingLeft (304-300+4)");
  eq(ghost.style.top, "4px", "ghost top must include editor paddingTop (102-100+2)");
  editorEl.dispatch("keydown", { key: "Tab", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  deep(fills, ["让它把那两处老按钮补齐并自测"]);
  eq(sibling.style.visibility ?? "", "", "sibling placeholder visibility must be restored after Tab fill");
  eq(ctrl.show("第二条预测", { sequence: 43 }), true);
  eq(sibling.style.visibility, "hidden");
  ctrl.clear();
  eq(sibling.style.visibility ?? "", "", "clear must restore sibling placeholder");
  ctrl.dispose(); shell.remove(); sibling.remove();
});

test("GhostBeta-2: dual draft shows only the plain goal in the ghost line and Tab fills only the plain draft", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document,
    window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  const dual = "【大白话目标（可直接改）】\n帮我把小窗调到右边\n【给主 AI 的工程细节】\n改 styles.ts";
  eq(ctrl.show(dual, { sequence: 51 }), true);
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost);
  eq(ghost.textContent, "帮我把小窗调到右边⇥ Tab");
  excludes(ghost.textContent, "大白话目标", "工程细节", "styles.ts");
  eq(ctrl.currentText(), "帮我把小窗调到右边", "Tab buffer must contain only the plain draft");
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  deep(fills, ["帮我把小窗调到右边"], "Tab must fill only the plain draft, never the tech segment");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  eq(ctrl.show("纯单段预测词", { sequence: 52 }), true);
  eq(h.document.getElementById("t3-hud-prompt-ghost").textContent, "纯单段预测词⇥ Tab");
  ctrl.dispose(); m.shell.remove();
});


// GhostR2 regressions (R1 blind-review P1/P2): live scope guard, pending replay
// guard, scoped dismissals surviving reset, exact placeholder matching, fallbacks.

test("GhostR2-2: pendingShow replay and Tab recheck guard after running/muted/waiting_user/empty/user/autopilot refresh", async () => {
  for (const label of ["running", "muted", "waiting_user", "empty", "user", "autopilot"]) {
    const h = await mounted();
    const m = h.mountComposer();
    const docTrack = trackDocument(h.document);
    const fills = [];
    const live = { ok: true };
    const ctrl = h.hooks.createGhostSuggestController({
      document: h.document, window: h.window,
      safeFill: (t) => { fills.push(t); return { filled: true }; },
    });
    h.document.hidden = true;
    eq(ctrl.show("后台旧灰字-" + label, { sequence: 90, scopeKey: "t1", guard: () => live.ok }), false);
    live.ok = false;
    h.document.hidden = false; docTrack.fire("visibilitychange");
    eq(h.document.getElementById("t3-hud-prompt-ghost"), null, label + " refresh must not replay stale ghost");
    m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
    deep(fills, [], label + " Tab must not fill");
    h.document.hidden = true;
    eq(ctrl.show("不应挂起-" + label, { sequence: 91, scopeKey: "t1", guard: () => live.ok }), false);
    live.ok = true;
    h.document.hidden = false; docTrack.fire("visibilitychange");
    eq(h.document.getElementById("t3-hud-prompt-ghost"), null, label + " guard-false show must never pend");
    ctrl.dispose(); m.shell.remove();
  }
  const h = await mounted();
  const m = h.mountComposer();
  const fills = [];
  const live = { ok: true };
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document, window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  eq(ctrl.show("显示中预测", { sequence: 92, scopeKey: "t1", guard: () => live.ok }), true);
  ok(h.document.getElementById("t3-hud-prompt-ghost"));
  live.ok = false;
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  deep(fills, [], "Tab with a flipped guard must write nothing");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  ctrl.dispose(); m.shell.remove();
});

test("GhostR2-3: dismissed scoped by scopeKey+sequence, reset keeps dismissals, FIFO cap 64 evicts oldest", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document, window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  const key = (k) => m.editorEl.dispatch("keydown", { key: k, target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  eq(ctrl.show("t1 第五序预测", { sequence: 5, scopeKey: "t1" }), true);
  key("Escape");
  eq(ctrl.show("t1 第五序再弹", { sequence: 5, scopeKey: "t1" }), false);
  eq(ctrl.show("t2 第五序预测", { sequence: 5, scopeKey: "t2" }), true, "same sequence in another scope must show");
  key("Tab");
  deep(fills, ["t2 第五序预测"]);
  eq(ctrl.show("t1 切回第五序", { sequence: 5, scopeKey: "t1" }), false, "t1->t2->t1 same sequence must not reshow");
  eq(ctrl.show("t2 切回第五序", { sequence: 5, scopeKey: "t2" }), true, "Tab suspends only; a fresh show at the same sequence still pops");
  ctrl.reset();
  eq(ctrl.show("reset 后 t1 第五序", { sequence: 5, scopeKey: "t1" }), false, "reset must keep scoped dismissals");
  eq(ctrl.show("无作用域第五序", { sequence: 5 }), true, "legacy no-scopeKey dismissal is a separate key");
  key("Tab");
  ctrl.reset();
  eq(ctrl.show("legacy reset 后", { sequence: 5 }), true, "Tab never records a dismissal, reset or not");
  for (let s = 100; s < 170; s++) {
    eq(ctrl.show("fifo" + s, { sequence: s, scopeKey: "tF" }), true);
    key("Escape");
  }
  eq(ctrl.show("fifo 最旧应淘汰", { sequence: 100, scopeKey: "tF" }), true, "oldest dismissal must be FIFO-evicted beyond 64");
  key("Escape");
  eq(ctrl.show("fifo 最新仍拦截", { sequence: 169, scopeKey: "tF" }), false, "recent dismissal must survive the FIFO cap");
  ctrl.dispose(); m.shell.remove();
});

test("GhostR2-4: no aria-placeholder — exact-token precision, interactive/descendant/disabled: guards, throwing contains()", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const btn = h.document.createElement("button");
  btn.className = "disabled:pointer-events-none col-start-1";
  btn.textContent = "启用按钮";
  const exactBtn = h.document.createElement("button");
  exactBtn.className = "pointer-events-none col-start-1";
  exactBtn.textContent = "真按钮占位";
  const container = h.document.createElement("div");
  container.className = "pointer-events-none col-start-1";
  container.textContent = "容器提示";
  const innerBtn = h.document.createElement("button");
  innerBtn.textContent = "点我";
  container.appendChild(innerBtn);
  const unrelated = h.document.createElement("div");
  unrelated.className = "pointer-events-none relative";
  unrelated.textContent = "无关提示文本";
  const pure = h.document.createElement("div");
  pure.className = "pointer-events-none col-start-1 relative";
  pure.textContent = "纯网格占位文本";
  const throwing = h.document.createElement("div");
  throwing.className = "pointer-events-none col-start-1";
  throwing.textContent = "抛错占位文本";
  throwing.contains = () => { throw new Error("contains boom"); };
  const siblings = [btn, exactBtn, container, unrelated, pure, throwing];
  for (const el of siblings) h.document.body.appendChild(el);
  h.window.getComputedStyle = () => ({ paddingLeft: "0px", paddingTop: "0px", pointerEvents: "", position: "", font: "", lineHeight: "", color: "" });
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document, window: h.window,
    safeFill: () => ({ filled: true }),
  });
  let shown;
  assert.doesNotThrow(() => { shown = ctrl.show("占位精度预测", { sequence: 71 }); });
  eq(shown, true);
  eq(btn.style.visibility ?? "", "", "disabled: variant must never match the exact pointer-events-none token");
  eq(exactBtn.style.visibility ?? "", "", "interactive elements must never be hidden");
  eq(container.style.visibility ?? "", "", "containers with interactive descendants must never be hidden");
  eq(unrelated.style.visibility ?? "", "", "unrelated text without aria match or grid tokens must stay visible");
  eq(pure.style.visibility, "hidden", "exact pe-none+col-start-1 non-interactive sibling hides via the grid rule");
  eq(throwing.style.visibility ?? "", "", "throwing contains() must be skipped, not hidden, not thrown");
  ctrl.clear();
  eq(pure.style.visibility ?? "", "", "grid placeholder must be restored on clear");
  ctrl.dispose(); m.shell.remove();
  for (const el of siblings) el.remove();
});

test("GhostR2-5: blank-plain legacy dual never leaks tech segment; Infinity padding coerces to finite offset", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  m.editorEl._rect = { width: 600, height: 40, top: 102, right: 900, bottom: 142, left: 304, x: 304, y: 102 };
  m.shell._rect = { width: 600, height: 80, top: 100, right: 900, bottom: 180, left: 300, x: 300, y: 100 };
  h.window.getComputedStyle = (el) => el === m.editorEl
    ? { paddingLeft: "Infinity", paddingTop: "Infinity", pointerEvents: "", position: "", font: "", lineHeight: "", color: "" }
    : { paddingLeft: "0px", paddingTop: "0px", pointerEvents: "", position: "", font: "", lineHeight: "", color: "" };
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document, window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  const dual = "【大白话目标（可直接改）】\n【给主 AI 的工程细节】\n改 styles.ts";
  eq(ctrl.show(dual, { sequence: 81 }), false, "blank plain segment must show nothing");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "tech-only legacy draft must never leak into the ghost");
  deep(fills, [], "blank plain draft must fill nothing");
  eq(ctrl.show("纯大白话预测词", { sequence: 82 }), true);
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost);
  excludes(ghost.style.left ?? "", "Infinity");
  excludes(ghost.style.top ?? "", "Infinity");
  ok(Number.isFinite(Number.parseFloat(ghost.style.left)), "left must be finite: " + ghost.style.left);
  ok(Number.isFinite(Number.parseFloat(ghost.style.top)), "top must be finite: " + ghost.style.top);
  eq(ghost.style.left, "4px", "Infinity paddingLeft must coerce to 0 (rect delta only)");
  eq(ghost.style.top, "2px", "Infinity paddingTop must coerce to 0 (rect delta only)");
  eq(ctrl.currentText(), "纯大白话预测词");
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  deep(fills, ["纯大白话预测词"], "Tab must fill only the plain draft");
  ctrl.dispose(); m.shell.remove();
});


// Wave 10 regressions: Scheme A live-only ghost (no restore revival, no
// same-sequence deadlock) and a single plain-language draft everywhere.
const wave10Key = (m, key) => m.editorEl.dispatch("keydown", { key, target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
function wave10ClientState(sequence) {
  return {
    chatTurns: [{ role: "assistant", text: "历史答复", draftPrompt: W7B_HISTORY_DRAFT, verdict: "missing_items", decisionKind: "fix_gap" }],
    threadState: { sync: { sequence, state: "candidate_done" }, muted: false },
    lastFinal: null,
  };
}
function wave10FakeClient(threadId, state) {
  const scope = { environmentId: "local", projectId: "p1", projectRoot: "/tmp/p1", threadId, worktreeId: "w1" };
  return {
    state,
    epoch: () => 1,
    loadedScope: () => null,
    scopeNow: () => ({ ok: true, remote: false, scope }),
  };
}
function wave10Ctrl(h, fills) {
  return h.hooks.createGhostSuggestController({
    document: h.document, window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
}

test("Wave10-1: loadThread never revives a history draft ghost on open, refresh or switch-back", async () => {
  const h = createHarness({ rpcHandler: (a, p) => w7bChatRpc(a, p) });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(150);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "history draft must not revive on first load");
  click(h, "refresh"); await sleep(100);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "refresh must not revive from chatTurns");
  local(h, "t2"); await sleep(120);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "thread t2 must not revive a ghost");
  local(h, "t1"); await sleep(120);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "switch-back must not revive the old thread draft");
  wave10Key(m, "Tab");
  eq(m.calls.dispatch.length, 0, "Tab with no live ghost must write nothing");
  h.instance.dispose(); m.shell.remove();
});

test("Wave10-2: Esc blocks only automatic reshow in that scope+sequence; manual same-sequence still pops", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const fills = [];
  const ctrl = wave10Ctrl(h, fills);
  const ghost = () => h.document.getElementById("t3-hud-prompt-ghost");
  eq(typeof ctrl.showLive, "function", "showLive must exist");
  eq(typeof ctrl.revalidate, "function", "revalidate must exist");
  eq(ctrl.restore, undefined, "restore() must be deleted (Scheme A)");
  eq(typeof ctrl.dismiss, "function", "dismiss() is the Wave2 explicit-refusal API");
  eq(ctrl.dismissForClient, undefined, "dismissForClient() must be deleted");
  const clientA = wave10FakeClient("tA", wave10ClientState(10));
  const clientB = wave10FakeClient("tB", wave10ClientState(10));
  eq(ctrl.showLive("AUTO_A", clientA, () => false, { automatic: true }), true);
  wave10Key(m, "Escape");
  eq(ghost(), null);
  eq(ctrl.showLive("AUTO_A_AGAIN", clientA, () => false, { automatic: true }), false, "automatic same sequence+scope must not reshow after Esc");
  eq(ctrl.showLive("AUTO_B", clientB, () => false, { automatic: true }), true, "Esc in scope A must not block scope B at same sequence");
  wave10Key(m, "Escape");
  eq(ctrl.showLive("MANUAL_A", clientA, () => false), true, "manual same-sequence question must pop despite Esc");
  eq(ghost().textContent, "MANUAL_A⇥ Tab");
  wave10Key(m, "Tab");
  deep(fills, ["MANUAL_A"]);
  eq(ctrl.showLive("MANUAL_A2", clientA, () => false, {}), true, "manual with empty opts must also pop");
  ctrl.dispose(); m.shell.remove();
});

test("Wave10-3: revalidate() only clears a live ghost and never shows one", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const fills = [];
  const ctrl = wave10Ctrl(h, fills);
  ctrl.revalidate();
  eq(ctrl.isVisible(), false, "revalidate on an idle controller must never show a ghost");
  let autopilot = false;
  const isAp = () => autopilot;
  const scenarios = [
    ["running", (st) => { st.threadState.sync.state = "running"; }],
    ["waiting_user sync", (st) => { st.threadState.sync.state = "waiting_user"; }],
    ["muted", (st) => { st.threadState.muted = true; }],
    ["autopilot", () => { autopilot = true; }],
    ["sequence advanced", (st) => { st.threadState.sync.sequence = 11; }],
    ["lastFinal waiting_user", (st) => { st.lastFinal = { verdict: "waiting_user" }; }],
    ["lastFinal ask_decision", (st) => { st.lastFinal = { verdict: "complete", decision_kind: "ask_decision" }; }],
  ];
  for (const [name, flip] of scenarios) {
    autopilot = false;
    const st = wave10ClientState(10);
    const client = wave10FakeClient("tR", st);
    eq(ctrl.showLive("LIVE_" + name, client, isAp, { automatic: true }), true, name + " setup must show");
    flip(st);
    ctrl.revalidate();
    eq(ctrl.isVisible(), false, name + " must clear on revalidate");
    wave10Key(m, "Tab");
    deep(fills, [], name + " Tab after revalidate must write nothing");
  }
  autopilot = false;
  const st2 = wave10ClientState(10);
  const client2 = wave10FakeClient("tR", st2);
  eq(ctrl.showLive("STILL_LIVE", client2, isAp, { automatic: true }), true);
  ctrl.revalidate();
  eq(ctrl.isVisible(), true, "revalidate must keep a still-valid live ghost");
  wave10Key(m, "Tab");
  deep(fills, ["STILL_LIVE"]);
  ctrl.dispose(); m.shell.remove();
});

test("Wave10-4: hidden pending live ghost invalidated while hidden never pops when visible again", async () => {
  const h = await mounted();
  const docTrack = trackDocument(h.document);
  const m = h.mountComposer();
  const fills = [];
  const ctrl = wave10Ctrl(h, fills);
  const ghost = () => h.document.getElementById("t3-hud-prompt-ghost");
  const st = wave10ClientState(10);
  const client = wave10FakeClient("tH", st);
  h.document.hidden = true;
  eq(ctrl.showLive("HIDDEN_LIVE", client, () => false, { automatic: true }), false, "hidden show must pend, not display");
  eq(ghost(), null);
  st.threadState.sync.state = "running";
  h.document.hidden = false; docTrack.fire("visibilitychange");
  eq(ghost(), null, "stale pending ghost must not pop after visible");
  wave10Key(m, "Tab");
  deep(fills, []);
  const st2 = wave10ClientState(10);
  const client2 = wave10FakeClient("tH2", st2);
  h.document.hidden = true;
  eq(ctrl.showLive("HIDDEN_OK", client2, () => false, { automatic: true }), false);
  h.document.hidden = false; docTrack.fire("visibilitychange");
  eq(ghost() && ghost().textContent, "HIDDEN_OK⇥ Tab", "still-valid pending ghost must pop on visible");
  ctrl.dispose(); m.shell.remove();
});

// Plugin-level harness: direct flow calls at a fixed sequence, with the
// persisted-turns server simulation kept independent of optimistic UI state.
async function wave10Mount(t) {
  const source = uiSource.replace(/\bdispose:\s*disposePlugin\b/, "$&,client,flow,ghostCtrl");
  const persistedTurns = [];
  let sequence = 10, syncState = "candidate_done", muted = false, final = null;
  const h = makeHarness(dom, sandbox => vm.runInNewContext(source, sandbox, { filename: "ui.js" }), {
    rpcHandler(action, p) {
      const base = defaultRpc(action, p);
      if (action === "companion:supervise:start") return { ok: true, supervising: false };
      if (action === "companion:thread:state") return { ...base, supervising: false, muted, analyzedThrough: sequence, sync: { ...base.sync, sequence, state: syncState }, lastMessageAtMs: Date.now() - 1000 };
      if (action === "companion:analyze") {
        if (!p.automatic) {
          const append = turn => persistedTurns.push({ id: persistedTurns.length + 1, threadId: p.threadId, createdAtMs: Date.now(), ...turn });
          if (p.text && p.text.trim()) append({ role: "user", text: p.text });
          append({ role: "assistant", text: final.text, draftPrompt: final.primary_action && final.primary_action.draft_prompt ? final.primary_action.draft_prompt : null, decisionKind: final.decision_kind || null, verdict: final.verdict, refs: [] });
        }
        return { ...base, analysis: final };
      }
      if (action === "companion:chat:history") {
        const turns = persistedTurns.filter(turn => p.allThreads || turn.threadId === p.threadId).map(turn => ({ ...turn }));
        return { ok: true, turns, total: turns.length };
      }
      return base;
    },
  });
  const m = h.mountComposer();
  const instance = await mountPlugin(h);
  t.after(() => { instance.dispose(); m.shell.remove(); });
  ok(instance.client && instance.flow && instance.ghostCtrl, "expected access to the mounted plugin in the test VM");
  const ghostById = () => h.document.getElementById("t3-hud-prompt-ghost");
  const ghost = () => ghostById() ? ghostById().textContent : undefined;
  const writes = () => m.calls.dispatch.map(tr => tr.text);
  async function analyze(mode, automatic, decision, draft, verdict) {
    final = { type: "Final", text: "结论:" + decision, verdict: verdict || "complete", decision_kind: decision, primary_action: draft ? { draft_prompt: draft } : null, refs: [] };
    const before = rpcCalls(h, "analyze").length;
    await instance.flow.runAnalyzeUnified(mode, { automatic });
    deep(rpcCalls(h, "analyze").slice(before).map(p => [p.mode, p.automatic]), [[mode, automatic]]);
  }
  async function refresh(nextSequence, nextState) {
    if (nextSequence !== undefined) sequence = nextSequence;
    if (nextState !== undefined) syncState = nextState;
    const before = rpcCalls(h, "chat:history").length;
    await instance.client.loadThread();
    eq(rpcCalls(h, "chat:history").length, before + 1);
  }
  function assertNoTab() {
    const beforeWrites = writes().length;
    wave10Key(m, "Tab");
    eq(ghost(), undefined, "no ghost may be displayed");
    eq(writes().length, beforeWrites, "Tab must write nothing");
  }
  return {
    h, m, client: instance.client, flow: instance.flow, ghostCtrl: instance.ghostCtrl,
    ghost, writes, analyze, refresh, persistedTurns, assertNoTab,
    setSyncState(v) { syncState = v; }, setMuted(v) { muted = v; },
  };
}

test("Wave10-5: same sequence clear cases then manual new question pops plain ghost at once", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "SEED_DRAFT", "missing_items");
  eq(p.ghost(), "SEED_DRAFT⇥ Tab");
  const clears = [
    ["no-draft insufficient", "verdict", "fix_gap", null, "insufficient_evidence"],
    ["ready_to_close no-draft", "verdict", "ready_to_close", null, "complete"],
    ["waiting_user", "verdict", "propose_next_scope", "WAIT_DRAFT", "waiting_user"],
    ["ask_decision", "verdict", "ask_decision", "ASK_DRAFT", "complete"],
    ["translate_question", "translate_question", "propose_next_scope", "TRANS_DRAFT", "missing_items"],
  ];
  for (const [name, mode, decision, draft, verdict] of clears) {
    eq(p.ghost(), "SEED_DRAFT⇥ Tab", name + " setup ghost");
    await p.analyze(mode, false, decision, draft, verdict);
    eq(p.ghost(), undefined, name + " must clear the old ghost immediately");
    await p.refresh();
    p.assertNoTab();
    await p.analyze("director", false, "fix_gap", W7B_DUAL_DRAFT, "missing_items");
    eq(p.ghost(), "让小窗默认靠右停好⇥ Tab", name + " manual new question must pop plain ghost at same sequence");
    wave10Key(p.m, "Escape");
    eq(p.ghost(), undefined);
    await p.analyze("director", false, "fix_gap", "SEED_DRAFT", "missing_items");
    eq(p.ghost(), "SEED_DRAFT⇥ Tab", name + " next manual must pop again (no deadlock)");
    const before = p.writes().length;
    wave10Key(p.m, "Tab");
    eq(p.writes().length, before + 1, name + " Tab must fill the reseeded manual draft");
    eq(p.writes().at(-1), "SEED_DRAFT");
    await p.analyze("director", false, "fix_gap", "SEED_DRAFT", "missing_items");
    eq(p.ghost(), "SEED_DRAFT⇥ Tab", name + " reseed for next clear case");
  }
});

test("Wave10-6: automatic Esc blocks automatic same-sequence reshow but manual same-sequence still pops", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "SEED_W10", "missing_items");
  eq(p.ghost(), "SEED_W10⇥ Tab");
  await p.analyze("director", true, "propose_next_scope", "AUTO_W10");
  eq(p.ghost(), "AUTO_W10⇥ Tab");
  wave10Key(p.m, "Escape");
  eq(p.ghost(), undefined);
  await p.analyze("director", true, "propose_next_scope", "AUTO_W10_AGAIN");
  eq(p.ghost(), undefined, "automatic same sequence must not reshow after Esc");
  await p.refresh();
  eq(p.ghost(), undefined, "refresh must not revive the Esc-dismissed automatic ghost");
  await p.analyze("director", false, "fix_gap", "MANUAL_W10", "missing_items");
  eq(p.ghost(), "MANUAL_W10⇥ Tab", "manual same sequence must pop despite Esc");
  wave10Key(p.m, "Tab");
  eq(p.writes().at(-1), "MANUAL_W10");
});

test("Wave10-7: silent local/remote switch Tab writes nothing; toggleMute clears live ghost at once", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "SILENT_SEED", "missing_items");
  eq(p.ghost(), "SILENT_SEED⇥ Tab");
  w6bMoveSilently(p.h);
  wave10Key(p.m, "Tab");
  deep(p.writes(), [], "Tab after silent local switch must write nothing");
  eq(p.ghost(), undefined);

  const p2 = await wave10Mount(t);
  await p2.analyze("director", false, "fix_gap", "SILENT_SEED_R", "missing_items");
  eq(p2.ghost(), "SILENT_SEED_R⇥ Tab");
  w6bMoveSilently(p2.h, true);
  wave10Key(p2.m, "Tab");
  deep(p2.writes(), [], "Tab after silent remote switch must write nothing");
  eq(p2.ghost(), undefined);

  const p3 = await wave10Mount(t);
  await p3.analyze("director", false, "fix_gap", "MUTE_SEED", "missing_items");
  eq(p3.ghost(), "MUTE_SEED⇥ Tab");
  await sleep(50);
  click(p3.h, "mute-toggle");
  await sleep(80);
  eq(p3.ghost(), undefined, "toggleMute on must clear the live ghost immediately");
});

// Wave10-8a: automatic ghosts stay strictly gated on running/sequence/muted/waiting_user.
for (const signal of ["running", "waiting_user", "muted", "sequence"]) {
  test("Wave10-8a automatic: thread reload with " + signal + " revalidates the live ghost away", async t => {
    const p = await wave10Mount(t);
    await p.analyze("director", true, "propose_next_scope", "AUTO_LIVE_W10", "missing_items");
    eq(p.ghost(), "AUTO_LIVE_W10⇥ Tab");
    if (signal === "sequence") await p.refresh(11);
    else if (signal === "muted") { p.setMuted(true); await p.refresh(); }
    else await p.refresh(undefined, signal);
    eq(p.ghost(), undefined, signal + " reload must clear the automatic ghost via revalidate");
    p.assertNoTab();
  });
}

test("Wave10-8a automatic: initial running never shows an automatic ghost", async t => {
  const p = await wave10Mount(t);
  await p.refresh(undefined, "running");
  await p.analyze("director", true, "propose_next_scope", "AUTO_RUNNING_W10", "missing_items");
  eq(p.ghost(), undefined, "automatic ghost must not pop while the main thread is running");
  p.assertNoTab();
});

// Wave10-8b: a manual question asked while the main thread runs must pop its plain draft at once.
test("Wave10-8b manual: initial running pops at once and survives running/sequence refresh until Tab", async t => {
  const p = await wave10Mount(t);
  await p.refresh(undefined, "running");
  await p.analyze("director", false, "fix_gap", "MANUAL_RUNNING_W10", "missing_items");
  eq(p.ghost(), "MANUAL_RUNNING_W10⇥ Tab", "manual ghost must pop while the main thread is running");
  await p.refresh(undefined, "running");
  eq(p.ghost(), "MANUAL_RUNNING_W10⇥ Tab", "running refresh must keep the manual ghost");
  await p.refresh(11);
  eq(p.ghost(), "MANUAL_RUNNING_W10⇥ Tab", "sequence advance must keep the manual ghost");
  const before = p.writes().length;
  wave10Key(p.m, "Tab");
  eq(p.writes().length, before + 1, "Tab must write the manual draft after running/sequence refresh");
  eq(p.writes().at(-1), "MANUAL_RUNNING_W10");
});

// Wave10-8c: manual ghosts still die on waiting_user/muted/silent switch.
for (const signal of ["waiting_user", "muted"]) {
  test("Wave10-8c manual: thread reload with " + signal + " revalidates the live ghost away", async t => {
    const p = await wave10Mount(t);
    await p.analyze("director", false, "fix_gap", "MANUAL_LIVE_W10", "missing_items");
    eq(p.ghost(), "MANUAL_LIVE_W10⇥ Tab");
    if (signal === "muted") { p.setMuted(true); await p.refresh(); }
    else await p.refresh(undefined, signal);
    eq(p.ghost(), undefined, signal + " reload must clear the manual ghost via revalidate");
    p.assertNoTab();
  });
}

test("Wave10-8c manual: silent thread switch clears the manual ghost on Tab", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "MANUAL_SILENT_W10", "missing_items");
  eq(p.ghost(), "MANUAL_SILENT_W10⇥ Tab");
  w6bMoveSilently(p.h);
  p.assertNoTab();
});

test("Wave10-9: drawer workspace shows and fills only the plain draft from a legacy dual draft", async () => {
  const h = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: W7B_DUAL_DRAFT } }, revision: 3, rounds: 1 }
    : defaultRpc(a, p));
  const comp = h.mountComposer();
  click(h, "analyze"); await sleep(80);
  const html = pane(h).innerHTML;
  includes(html, "让小窗默认靠右停好");
  excludes(html, "【大白话目标（可直接改）】", "【给主 AI 的工程细节】", "工程细节XYZ");
  click(h, "fill-draft"); await sleep(80);
  eq(comp.calls.dispatch.at(-1).text, "让小窗默认靠右停好", "drawer fill must insert only the plain draft");
  h.instance.dispose(); comp.shell.remove();
});

test("Wave10-10: handoff markdown fills verbatim even when it contains dual-draft headings", async () => {
  const markdown = "# 项目交接单\n【给主 AI 的工程细节】这一行必须原样保留\n- 第二行";
  const strat = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:apply") && p.op === "packHandoff") return { ok: true, revision: 2, handoffPackage: markdown };
    if (a.includes(":strategy:")) return strat(a, p);
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "rule-1"), "check rule-1"); await sleep();
  bubbleAction(h, "memory-pack-selected"); await sleep(80);
  eq(rpcCalls(h,"brief:refresh").length, 0);
  eq(comp.calls.dispatch.at(-1).text, markdown, "handoff must fill the markdown verbatim");
  h.instance.dispose(); comp.shell.remove();
});

test("Wave10-11: pure single-section draft verbatim; tech-only legacy and advisor dual drafts stay plain-only", async () => {
  const hp = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "纯单段答复", refs: [], primary_action: { draft_prompt: "纯单段草稿XYZ" } }, revision: 3, rounds: 1 }
    : defaultRpc(a, p));
  const compP = hp.mountComposer(); openBubble(hp); await sleep();
  setBubbleInput(hp, "看看纯单段");
  bubbleAction(hp, "bubble-ask"); await sleep(80);
  includes(bubble(hp).innerHTML, "纯单段草稿XYZ");
  eq(hp.document.getElementById("t3-hud-prompt-ghost").textContent, "纯单段草稿XYZ⇥ Tab");
  wave10Key(compP, "Tab");
  eq(compP.calls.dispatch.at(-1).text, "纯单段草稿XYZ", "Tab must fill the pure single-section draft verbatim");
  hp.instance.dispose(); compP.shell.remove();

  const techOnly = "【大白话目标（可直接改）】\n【给主 AI 的工程细节】ONLY_TECH_XYZ";
  const ht = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "畸形旧答复", refs: [], primary_action: { draft_prompt: techOnly } }, revision: 3, rounds: 1 }
    : defaultRpc(a, p));
  const compT = ht.mountComposer(); openBubble(ht); await sleep();
  setBubbleInput(ht, "看看畸形旧草稿");
  bubbleAction(ht, "bubble-ask"); await sleep(80);
  excludes(bubble(ht).innerHTML, "ONLY_TECH_XYZ", "【给主 AI 的工程细节】", '<details class="t3-comp-details">');
  eq(bubble(ht).querySelector('[data-bubble-action="primary"]'), null, "tech-only legacy draft must offer no fill button");
  eq(ht.document.getElementById("t3-hud-prompt-ghost"), null, "tech-only legacy draft must show no ghost");
  wave10Key(compT, "Tab");
  eq(compT.calls.dispatch.length, 0, "tech-only legacy draft must fill nothing");
  ht.instance.dispose(); compT.shell.remove();

  const ha = await mounted((a, p) => a.endsWith("advisor:run")
    ? { ok: true, advice: { ...ADVICE, draftPrompt: W7B_DUAL_DRAFT }, brief: BRIEF, markdown: BRIEF_MARKDOWN }
    : defaultRpc(a, p));
  const compA = ha.mountComposer(); openBubble(ha); await sleep();
  syntheticAction(ha,"quick-advisor"); await sleep(80);
  excludes(bubble(ha).innerHTML, "工程细节XYZ", "【给主 AI 的工程细节】", '<details class="t3-comp-details">');
  primary(ha); await sleep(80);
  eq(compA.calls.dispatch.at(-1).text, "让小窗默认靠右停好", "advisor primary must fill only the plain draft");
  ha.instance.dispose(); compA.shell.remove();
});

// Wave 10 R2: handoff verbatim passthrough to bubble preview and primary refills.
test("Wave10 R2-1: handoff with legacy dual separators stays verbatim through preview and primary, then resets", async () => {
  const markdown = "# 项目交接单\n【大白话目标（可直接改）】把报表导出来\n【给主 AI 的工程细节】\n交接单后半段RAW_KEEP\n- 收尾行";
  const strat = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:apply") && p.op === "packHandoff") return { ok: true, revision: 2, handoffPackage: markdown };
    if (a.includes(":strategy:")) return strat(a, p);
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "普通答复", refs: [], primary_action: { draft_prompt: W7B_DUAL_DRAFT } }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer({ editorOpts: { text: "主框已有字XXX" } });
  openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "rule-1"), "check rule-1"); await sleep();
  bubbleAction(h, "memory-pack-selected"); await sleep(80);
  bubbleAction(h, "view-chat"); await sleep();
  let html = bubble(h).innerHTML;
  ok(/<pre class="t3-comp-bubble-draft">[^<]*交接单后半段RAW_KEEP/.test(html), "handoff preview must keep RAW_KEEP verbatim: " + html.slice(-500));
  eq(h.copied.at(-1), markdown, "handoff clipboard must keep the full markdown when composer is non-empty");
  eq(comp.calls.dispatch.length, 0, "non-empty composer must not be overwritten");
  primary(h); await sleep(80);
  html = bubble(h).innerHTML;
  eq(h.copied.at(-1), markdown, "primary with non-empty composer must copy the full handoff markdown, not a plain-truncated draft");
  ok(/<pre class="t3-comp-bubble-draft">[^<]*交接单后半段RAW_KEEP/.test(html), "primary refill must keep bubble preview verbatim");
  ok(bubble(h).querySelector('[data-bubble-action="primary"]'), "primary button must stay after refill");
  comp.view.state.doc = makeDoc("", false);
  primary(h); await sleep(80);
  eq(comp.calls.dispatch.at(-1)?.text, markdown, "primary must dispatch the full handoff markdown into the cleared composer");
  ok(bubble(h).querySelector('[data-bubble-action="primary"]'), "primary button must stay after a successful fill");
  comp.view.state.doc = makeDoc("", false);
  primary(h); await sleep(80);
  eq(comp.calls.dispatch.at(-1)?.text, markdown, "second primary click must fill the full handoff markdown again");
  setBubbleInput(h, "普通手动提问XYZ");
  bubbleAction(h, "bubble-ask"); await sleep(80);
  html = bubble(h).innerHTML;
  includes(html, "让小窗默认靠右停好");
  excludes(html, "交接单后半段RAW_KEEP", "工程细节XYZ", "【给主 AI 的工程细节】");
  const copiedBefore = h.copied.length;
  comp.view.state.doc = makeDoc("", false);
  eq(bubble(h).querySelector('[data-bubble-action="primary"]'), null, "no duplicate primary button after normal draft enters history tray");
  const plainFill = bubble(h).querySelectorAll('[data-bubble-action="history-fill-draft"]').at(-1);
  ok(plainFill, "plain draft history fill button present");
  bubble(h).dispatch("click", { target: plainFill }); await sleep(80);
  eq(comp.calls.dispatch.at(-1)?.text, "让小窗默认靠右停好", "after a normal draft, primary must strip the tech segment again (isHandoff reset)");
  eq(h.copied.length, copiedBefore, "successful plain fill must not copy");
  h.instance.dispose(); comp.shell.remove();
});

test("Wave10 R2-2: handoff starting with the tech heading stays verbatim in preview and primary", async () => {
  const markdown = "【给主 AI 的工程细节】\n交接单开头RAW_KEEP2\n- 第二行";
  const strat = strategyFixture();
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:apply") && p.op === "packHandoff") return { ok: true, revision: 2, handoffPackage: markdown };
    if (a.includes(":strategy:")) return strat(a, p);
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer({ editorOpts: { text: "主框已有字YYY" } });
  openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "rule-1"), "check rule-1"); await sleep();
  bubbleAction(h, "memory-pack-selected"); await sleep(80);
  bubbleAction(h, "view-chat"); await sleep();
  const html = bubble(h).innerHTML;
  ok(/<pre class="t3-comp-bubble-draft">[^<]*交接单开头RAW_KEEP2/.test(html), "tech-heading handoff must show a verbatim preview instead of vanishing: " + html.slice(-500));
  eq(h.copied.at(-1), markdown, "tech-heading handoff must copy verbatim");
  primary(h); await sleep(80);
  eq(h.copied.at(-1), markdown, "primary must copy the tech-heading handoff verbatim, not silently no-op on an empty plain draft");
  ok(bubble(h).querySelector('[data-bubble-action="primary"]'), "primary button must stay for the tech-heading handoff");
  comp.view.state.doc = makeDoc("", false);
  primary(h); await sleep(80);
  eq(comp.calls.dispatch.at(-1)?.text, markdown, "primary must dispatch the tech-heading handoff verbatim into the cleared composer");
  h.instance.dispose(); comp.shell.remove();
});

// ---- Wave 11B: ready_to_close silent Tab ghost (non-L2) + L2 hard stop + supervision 1.2s edge retry ----
test("Wave11B-1: automatic ready_to_close with draft pops silent Tab ghost, bubble/pill stay hidden, Tab fills without sending", async t => {
  const p = await wave10Mount(t);
  const clicks = { send: 0 };
  const sendBtn = p.h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; p.m.shell.appendChild(sendBtn);
  await p.analyze("director", true, "ready_to_close", "帮我把这些改动推送到 GitHub", "complete");
  eq(bubble(p.h).innerHTML, "", "ready_to_close must not pop a bubble");
  eq(microPill(p.h).hidden, true, "ready_to_close must keep the micro pill hidden");
  eq(p.ghost(), "帮我把这些改动推送到 GitHub⇥ Tab", "automatic ready_to_close draft must pop the silent Tab ghost at once");
  deep(p.writes(), [], "automatic ready_to_close must not fill before Tab");
  eq(clicks.send, 0, "automatic ready_to_close must never click send");
  wave10Key(p.m, "Tab");
  deep(p.writes(), ["帮我把这些改动推送到 GitHub"], "Tab must fill the full ready_to_close draft");
  eq(clicks.send, 0, "Tab fill must never auto-send");
});

test("Wave11B-2: automatic ready_to_close with draft under L2 hard-stops, toasts, never sends, shows no ghost", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", decision_kind: "ready_to_close", text: "都完成了", refs: [], primary_action: { draft_prompt: "帮我把这些改动推送到 GitHub" } }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h);
  await sleep(300);
  ok(rpcCalls(h, "analyze").filter((p) => p.automatic).length >= 1, "L2 ready_to_close case must run through automatic analyze");
  ok(h.toasts.some((t) => t.includes("用户需求已全部完成，托管自动结束")), "L2 ready_to_close must hard-stop with the completion toast");
  eq(clicks.send, 0, "L2 ready_to_close must never click send");
  eq(m.calls.dispatch.length, 0, "L2 ready_to_close must never fill the composer");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "L2 ready_to_close must show no Tab ghost");
  h.instance.dispose(); m.shell.remove();
});

for (const [label, stop] of [
  ["Wave11B-3: dispose", ({ h }) => h.instance.dispose()],
  ["Wave11B R2-1: visibility change", ({ h, events }) => { h.document.hidden = true; events.fire("visibilitychange"); }],
  ["Wave11B R2-2: scope change", ({ h }) => local(h, "next")],
]) test(label + " cancels all three pending read timers including stale callbacks", async t => {
  const timers = new Map();
  const h = createHarness({ rpcHandler(a, p) {
    return a.endsWith("thread:state") ? { ...defaultRpc(a, p), ...candidate(10, "running") } : defaultRpc(a, p);
  } });
  const events = trackDocument(h.document);
  h.ctx.later = (fn, delay) => { timers.set(fn, delay); return fn; };
  h.ctx.cancelTimer = fn => timers.delete(fn);
  h.instance = await mountPlugin(h);
  t.after(() => { h.document.hidden = false; h.instance.dispose(); });
  for (const isRunning of [true, false, false]) h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning } });
  const pending = () => [...timers.entries()].filter(([, delay]) => [400, 3000, 6500].includes(delay));
  const stale = pending(); deep(stale.map(([, delay]) => delay), [400, 3000, 6500]);
  stop({ h, events }); await flushRpc(); deep(pending(), []);
  const before = rpcCalls(h, "thread:state").length;
  for (const [fn] of stale) fn();
  await flushRpc();
  eq(rpcCalls(h, "thread:state").length, before); eq(rpcCalls(h, "analyze").length, 0);
  eq(rpcCalls(h, "tab:predict").length, 0);
});

test("Wave11B R2-3: rounds=maxRounds=5 leaves L1 read-only and stays capped for L2 autopilot", async () => {
  async function mountBudgetCase(l2AutoSendExperimental) {
    const h = createHarness({ rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { protocolVersion: 3, authGeneration: 4, sessionRevision: 7, pendingL2: null, supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 5, muted: false, lastMessageAtMs: Date.now() - 1000 };
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差收尾", refs: [], primary_action: { draft_prompt: "请收尾" } }, revision: 3, rounds: 6 };
      return defaultRpc(a, p);
    } });
    const m = h.mountComposer();
    h.instance = await mountPlugin(h);
    await sleep(300);
    const count = rpcCalls(h, "analyze").filter((p) => p.automatic && p.mode === "director").length;
    h.instance.dispose(); m.shell.remove();
    return count;
  }
  eq(await mountBudgetCase(false), 0, "L1 read-only supervision must never auto-analyze");
  eq(await mountBudgetCase(true), 0, "L2 autopilot supervision must stay capped at rounds=maxRounds=5");
});

// ---- Wave 11B R3 (P1-04): background isolation across countdown, Advisor and refresh ----
test("Wave11B R3-1: L2 countdown stops on visibilitychange or a silent hidden transition before fill/send", async t => {
  const cases = await Promise.all([true, false].map(async fireEvent => {
    const h = createHarness({ rpcHandler(a, p) {
      const result = defaultRpc(a, p);
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { ...result, supervising: true, analyzedThrough: 0, lastMessageAtMs: Date.now() };
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "请补齐并自测", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null }, executionDraft: FILL_TEMPLATE, revision: 3, rounds: 1 };
      return result;
    } });
    const events = trackDocument(h.document);
    const m = h.mountComposer(), clicks = { send: 0 };
    const dispatch = m.view.dispatch.bind(m.view);
    m.view.dispatch = tr => { dispatch(tr); m.view.state.doc = makeDoc(tr._text, false); };
    const send = h.document.createElement("button");
    send.setAttribute("aria-label", "发送消息"); send.click = () => clicks.send++; m.shell.appendChild(send);
    t.after(() => { h.document.hidden = false; h.instance?.dispose(); m.shell.remove(); });
    h.instance = await mountPlugin(h);
    includes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停");
    h.document.hidden = true;
    if (fireEvent) events.fire("visibilitychange");
    return { h, m, clicks, immediate: bubble(h).innerHTML };
  }));
  await sleep(3600);
  deep(cases.map(({ clicks, m }) => ({ send: clicks.send, dispatch: m.calls.dispatch.length })),
    [{ send: 0, dispatch: 0 }, { send: 0, dispatch: 0 }]);
  excludes(cases[0].immediate, "后自动发送给主 AI");
  includes(cases[0].immediate, "页面切到后台，自动托管已暂停。");

  const { h } = cases[0];
  let escalations = 0;
  const ctrl = h.hooks.createAutopilotController({ permit: unitPermit, document: h.document, onStallEscalate: () => escalations++ });
  t.after(() => ctrl.dispose());
  const input = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent" };
  for (let i = 0; i < 2; i++) {
    const result = ctrl.evaluateAndSchedule(input);
    eq(result.scheduled, false);
    eq(result.pausedReason, "页面在后台，自动托管已暂停。");
  }
  eq(escalations, 0, "hidden evaluations must not trigger the consecutive-missing Advisor");
});

test("Wave11B R3-2: retired automatic Advisor radar never fires hidden or visible", async t => {
  const advisorHint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20 };
  const h = createHarness({ rpcHandler: (a, p) => a.endsWith("thread:state")
    ? { ...defaultRpc(a, p), supervising: true, advisorHint } : defaultRpc(a, p) });
  const events = trackDocument(h.document);
  h.document.hidden = true; h.instance = await mountPlugin(h);
  t.after(() => { h.document.hidden = false; h.instance.dispose(); });
  eq(rpcCalls(h, "advisor:run").length, 0);
  h.document.hidden = false; events.fire("visibilitychange"); await flushRpc();
  click(h, "refresh"); await flushRpc();
  eq(rpcCalls(h, "advisor:run").length, 0); eq(rpcCalls(h, "analyze").length, 0);
});

test("Wave11B R3-3: hidden task-runtime edges and SSE timers never refresh or analyze", async t => {
  let ready = false;
  const h = createHarness({ rpcHandler(a, p) {
    if (ready && a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, analyzedThrough: 0, lastMessageAtMs: Date.now() };
    return defaultRpc(a, p);
  } });
  const timers = new Map();
  h.ctx.later = (fn, delay) => { timers.set(fn, delay); return fn; };
  h.ctx.cancelTimer = fn => timers.delete(fn);
  h.instance = await mountPlugin(h);
  t.after(() => { h.document.hidden = false; h.instance.dispose(); });
  ready = true;
  const counts = () => ["thread:state", "analyze"].map(action => rpcCalls(h, action).length);
  const before = counts();
  const fire = async delay => {
    const fn = [...timers.keys()].find(fn => timers.get(fn) === delay);
    ok(fn, `expected a foreground ${delay}ms refresh timer`);
    timers.delete(fn); fn(); await sleep();
  };
  h.document.hidden = true;
  for (const isRunning of [true, false]) h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning } });
  const armedInBackground = [...timers.values()].includes(400);
  h.document.hidden = false;
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  h.document.hidden = true;
  await fire(600);
  deep({ armedInBackground, counts: counts() }, { armedInBackground: false, counts: before });
  h.document.hidden = false;
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  await fire(600);
  deep(counts(), [before[0] + 1, before[1]], "visible SSE only reads the thread");
});

// ---- Wave 2 (V3 protocol + ghost separation + 36px chat view) ----
const compSrc = name => fs.readFileSync(path.join(REPO, "hud-ui/src/companion", name), "utf8");
const compLines = name => compSrc(name).split("\n").length;

test("Wave2 files+lines: protocol-v3/plugin-lifecycle/ghost-candidate/chat-view/grill-cards exist, bubble-ops+steward+handoff deleted, line caps", () => {
  for (const f of ["protocol-v3.ts", "plugin-lifecycle.ts", "ghost-candidate.ts", "chat-view.ts"]) {
    ok(fs.existsSync(path.join(REPO, "hud-ui/src/companion", f)), f + " must exist");
  }
  eq(fs.existsSync(path.join(REPO, "hud-ui/src/companion/bubble-ops.ts")), false, "bubble-ops.ts must be deleted");
  ok(compLines("types.ts") <= 500, "types.ts lines=" + compLines("types.ts"));
  ok(compLines("index.ts") <= 320, "index.ts lines=" + compLines("index.ts"));
  ok(compLines("companion-client.ts") <= 500, "companion-client.ts lines=" + compLines("companion-client.ts"));
  ok(fs.existsSync(path.join(REPO, "hud-ui/src/companion/grill-cards.ts")), "grill-cards.ts must exist");
  eq(fs.existsSync(path.join(REPO, "hud-ui/src/companion/steward-actions.ts")), false, "steward-actions.ts must be deleted (Wave3B retirement)");
  eq(fs.existsSync(path.join(REPO, "hud-ui/src/companion/handoff-types.ts")), false, "handoff-types.ts must be deleted (Wave3B retirement)");
  const files = fs.readdirSync(path.join(REPO, "hud-ui/src/companion")).filter(f => f.endsWith(".ts"));
  eq(files.includes("supervision.ts"), false, "the foreground prediction controller must stay retired");
  ok(files.length <= 31, "companion ts files=" + files.length + " must stay <= 31 (v1.7.4 hard gate)");
  const over = files.filter(f => compLines(f) > 500).map(f => f + "=" + compLines(f));
  deep(over, [], "companion files over 500 lines");
  includes(compSrc("types.ts"), "protocol-v3");
  excludes(compSrc("types.ts"), "export function narrowFinalV3");
});

test("Wave2 protocol-v3 pure narrowing: FinalV3/StrategyCard/SessionMeta + analyze payload hygiene", async () => {
  const { hooks } = await mounted();
  for (const k of ["narrowFinalV3", "narrowStrategyCard", "narrowSessionMeta", "buildAnalyzeExtra", "stableThreadKeyOfPayload"]) {
    eq(typeof hooks[k], "function", k + " hook missing");
  }
  const fin = hooks.narrowFinalV3({ type: "Final", schema_version: 3, verdict: "missing_items", text: "还差", refs: ["m1"], decision_kind: "fix_gap", suggested_reply: "建议这样回", execution_intent: null, primary_action: { draft_prompt: "旧草稿" } });
  ok(fin); eq(fin.schema_version, 3); eq(fin.suggested_reply, "建议这样回"); eq(fin.execution_intent, null);
  eq(fin.primary_action.draft_prompt, "旧草稿");
  const bad = hooks.narrowFinalV3({ schema_version: 3, verdict: "missing_items", text: "x", refs: [], suggested_reply: "s", execution_intent: "run arbitrary shell" });
  eq(bad.execution_intent, null, "unknown execution_intent must degrade to null");
  const card = hooks.narrowStrategyCard({ revision: 4, mode: "active", items: [{ id: "i1", kind: "goal", text: "目标", source: "manual" }, { id: "i2", kind: "evil", text: "坏" }], preferences: { a: 1 }, ephemeral: false });
  eq(card.revision, 4); eq(card.mode, "active"); eq(card.items.length, 1); eq(card.items[0].text, "目标");
  const meta = hooks.narrowSessionMeta({ sessionRevision: 9, modelOverride: { backend: "codex", modelId: "gpt-6.3-astra", effort: "max" }, pendingL2: null, rounds: 2, grill: { status: "idle" } });
  eq(meta.sessionRevision, 9); eq(meta.modelOverride.modelId, "gpt-6.3-astra"); eq(meta.rounds, 2);
  const extra = hooks.buildAnalyzeExtra({ mode: "ask", text: "你好", automatic: false, protocolVersion: 3, requestId: undefined, baseRevision: undefined, intent: undefined });
  eq(Object.hasOwn(extra, "history"), false); eq(Object.hasOwn(extra, "requestId"), false);
  eq(Object.hasOwn(extra, "baseRevision"), false); eq(Object.hasOwn(extra, "intent"), false);
  eq(extra.protocolVersion, 3); eq(extra.mode, "ask"); eq(extra.text, "你好");
  ok(!JSON.stringify(extra).includes(":null"), "no explicit null in analyze payload: " + JSON.stringify(extra));
  const k1 = hooks.stableThreadKeyOfPayload({ environmentId: "local", projectId: "p1", worktreeId: "w1", threadId: "t1" });
  const k2 = hooks.stableThreadKeyOfPayload({ environmentId: "local", projectId: "p1", worktreeId: "w2", threadId: "t1" });
  eq(k1, JSON.stringify(["local", "p1", "w1", "t1"])); ok(k1 !== k2, "worktreeId must scope the stable key");
});

test("Wave2 analyze/rewrite payloads carry 0 history and no explicit null optionals", async () => {
  const h = await mounted(); h.mountComposer(); openBubble(h); await sleep();
  setBubbleInput(h, "现在进度如何");
  bubbleAction(h, "bubble-ask"); await sleep();
  const analyze = rpcCalls(h, "analyze").at(-1);
  ok(analyze); eq(Object.hasOwn(analyze, "history"), false, "history must not be uploaded");
  for (const k of ["requestId", "baseRevision", "intent", "protocolVersion"]) {
    if (Object.hasOwn(analyze, k)) { ok(analyze[k] !== null, k + " must not be explicit null"); }
  }
  if (Object.hasOwn(analyze, "protocolVersion")) eq(analyze.protocolVersion, 3);
  const bubbleSrcText = compSrc("bubble-flow.ts");
  excludes(bubbleSrcText, 'extra["history"]', ".slice(-6)", ".slice(-12)");
});

test("Wave2 autopilot hard isolation: suggested/primary drafts and protocol!=3 never auto-send; execution_intent may", async () => {
  const h = await mounted(), hooks = h.hooks, m = h.mountComposer();
  const sends = []; let seq = 0; const pending = new Map();
  const ctrl = hooks.createAutopilotController({ permit: unitPermit,
    document: h.document, countdownSecs: 1,
    later: (fn) => { const id = ++seq; pending.set(id, fn); return id; },
    cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async (d) => { sends.push(d); return { sent: true, filled: true }; },
  });
  const runTimers = () => { let g = 0; while (pending.size && g++ < 8) { const [id, fn] = pending.entries().next().value; pending.delete(id); fn(); } };
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "complete", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", executionDraft: FILL_TEMPLATE, draftSource: "execution_intent", draft: "请重新核验缺口" };
  eq(ctrl.evaluateAndSchedule({ ...base, draftSource: "suggested_reply", executionIntent: null }).scheduled, false, "suggested_reply must never enter L2");
  eq(ctrl.evaluateAndSchedule({ ...base, draftSource: "primary_action", executionIntent: null }).scheduled, false, "primary_action draft must never enter L2");
  eq(ctrl.evaluateAndSchedule({ ...base, protocolVersion: 2 }).scheduled, false, "protocolVersion!=3 locks L2");
  eq(ctrl.evaluateAndSchedule(base).scheduled, true, "V3 execution_intent draft may schedule");
  runTimers(); await sleep(10); deep(sends, [FILL_TEMPLATE]);
  ctrl.dispose(); m.shell.remove();
});

test("Wave2 ghost candidate store: auto vs manual validity split", async () => {
  const { hooks } = await mounted();
  eq(typeof hooks.createGhostCandidateStore, "function", "createGhostCandidateStore hook missing");
  const store = hooks.createGhostCandidateStore();
  const auto = store.set({ text: "自动建议", scopeSignature: "sig1", sourceSequence: 10, exchangeId: "ex-auto", source: "auto" });
  const manual = store.set({ text: "手动建议", scopeSignature: "sig1", sourceSequence: 10, exchangeId: "ex-9", source: "manual" });
  eq(store.current().text, "手动建议"); ok(manual.generation > auto.generation);
  eq(store.isCurrentFor({ sourceSequence: 99, exchangeId: "ex-9", scopeSignature: "sig1" }), true, "manual survives main-AI sequence advance");
  eq(store.isCurrentFor({ sourceSequence: 99, exchangeId: "ex-other", scopeSignature: "sig1" }), false);
  store.suspend(); eq(store.current().text, "手动建议", "suspend retains candidate"); eq(store.isSuspended(), true);
  const auto2 = store.set({ text: "自动2", scopeSignature: "sig1", sourceSequence: 10, exchangeId: "ex-auto", source: "auto" });
  eq(store.isCurrentFor({ sourceSequence: 11, exchangeId: "ex-auto", scopeSignature: "sig1" }), false, "auto dies when its sequence advances");
  eq(store.isCurrentFor({ sourceSequence: 10, exchangeId: "ex-auto", scopeSignature: "sig1" }), true);
  store.invalidate(); eq(store.current(), null); eq(store.isCurrentFor({ sourceSequence: 10, exchangeId: "ex-auto", scopeSignature: "sig1" }), false);
});

test("Wave2 ghost lifecycle: type-suspend, delete-to-empty 0-fill restore, Tab-fill-delete restore, sendingPending, Esc dismiss", async () => {
  const h = await mounted(); const m = h.mountComposer();
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({ document: h.document, window: h.window, safeFill: (t) => { fills.push(t); return { filled: true }; } });
  const setDoc = (t) => { m.editor.state.doc = makeDoc(t, false); m.editorEl.dispatch("input", { target: m.editorEl }); };
  eq(ctrl.show("第一行\n第二行建议全文", { sequence: 5 }), true);
  let ghost = h.document.getElementById("t3-hud-prompt-ghost"); ok(ghost);
  includes(ghost.textContent, "第一行\n第二行建议全文", "⇥ Tab");
  eq(ghost.style["whiteSpace"], "pre-wrap"); eq(ghost.style["WebkitLineClamp"], "3"); ok(ghost.style["textOverflow"] !== "ellipsis");
  setDoc("我打的字");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "typing suspends the ghost view");
  ok(ctrl.currentCandidate && ctrl.currentCandidate(), "candidate retained after typing suspend");
  setDoc("");
  ghost = h.document.getElementById("t3-hud-prompt-ghost"); ok(ghost, "delete-to-empty restores same candidate in place");
  includes(ghost.textContent, "第二行建议全文"); deep(fills, [], "restore must be 0 model/fill calls");
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  deep(fills, ["第一行\n第二行建议全文"], "Tab fills the full candidate text once");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "Tab fill suspends view, retains candidate");
  setDoc("第一行\n第二行建议全文"); ok(!h.document.getElementById("t3-hud-prompt-ghost"));
  setDoc("");
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "Tab-fill then delete-all restores ghost");
  deep(fills, ["第一行\n第二行建议全文"], "restore after Tab-delete is 0 additional fills");
  // Wave4B: Enter on the still-empty composer keeps the visible ghost (nothing to send yet).
  m.editorEl.dispatch("keydown", { key: "Enter", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "Wave4B empty-Enter keeps visible ghost");
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  setDoc("第一行\n第二行建议全文");
  m.editorEl.dispatch("keydown", { key: "Enter", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "sendingPending hides ghost immediately");
  setDoc("");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "sendingPending never flashes the stale ghost on empty");
  await sleep(1600);
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "failed send in same turn restores ghost");
  const sendButton = m.shell.appendChild(h.document.createElement("button"));
  sendButton.setAttribute("aria-label", "Send message");
  sendButton.click = () => m.shell.dispatch("click", { target: sendButton });
  setDoc("发送失败保留原文"); sendButton.click(); setDoc("");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  setDoc("发送失败保留原文"); await sleep(1600); setDoc("");
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "click failure restores after deletion");
  m.editorEl.dispatch("keydown", { key: "Escape", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  setDoc("");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "Esc dismisses candidate permanently");
  ctrl.dispose(); m.shell.remove();
});

test("Wave2 ghost IME: composition suspends and Tab is never intercepted while composing", async () => {
  const h = await mounted(); const m = h.mountComposer(); const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({ document: h.document, window: h.window, safeFill: (t) => { fills.push(t); return { filled: true }; } });
  eq(ctrl.show("中文建议", { sequence: 3 }), true);
  let prevented = false;
  m.editorEl.dispatch("keydown", { key: "Tab", isComposing: true, target: m.editorEl, preventDefault() { prevented = true; }, stopImmediatePropagation() {} });
  eq(prevented, false); deep(fills, []);
  m.editorEl.dispatch("compositionstart", { target: m.editorEl });
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "IME composition suspends ghost view");
  ctrl.dispose(); m.shell.remove();
});

test("Wave2 manual suggested_reply feeds ghost+Tab preview (not L2); primary_action alone does not auto-send", async () => {
  const final = { type: "Final", schema_version: 3, verdict: "missing_items", text: "还差自测", refs: [], decision_kind: "fix_gap", suggested_reply: "建议回复全文请补测", execution_intent: null, primary_action: null };
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith(":analyze")) return { ok: true, analysis: final, revision: 3, rounds: 1 };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), protocolVersion: 3, sessionRevision: 7 };
    if (a.endsWith("status")) return { ...defaultRpc(a, p), protocolVersion: 3, schemaVersion: 3, features: { privateMemory: true, grill: true, executionPermit: true } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h); await sleep(20);
  click(h, "analyze"); await sleep();
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost, "suggested_reply must surface as manual ghost preview"); includes(ghost.textContent, "建议回复全文请补测");
  h.instance.dispose(); m.shell.remove();
});

test("Wave2 36px topbar+composer: 对话/记忆/模式胶囊/◫⚙×, 0 badge/0 mem-strip/0 foot links, slash+model capsule, focus&Esc/outside", async () => {
  const h = createHarness(), events = trackDocument(h.document); h.mountComposer(); h.instance = await mountPlugin(h);
  const host = h.document.getElementById("t3-comp-mascot-host"), mascot = host.querySelector(".t3-comp-mascot-btn");
  const fire = (root, target) => {
    const path = []; for (let el = target; el; el = el.parentElement) path.push(el);
    const event = { target, composedPath: () => path };
    root.dispatch("click", event); events.fire("click", event);
  };
  fire(mascot, mascot); await sleep();
  const html = bubble(h).innerHTML;
  includes(html, "t3-comp-topbar", "侧聊", "接手与规矩", "旁听中", "⚙");
  excludes(html, "t3-comp-control-bar", "t3-comp-view-tabs", "t3-comp-view-badge", "t3-comp-mem-strip", "已自动记下", "交接进度给新对话");
  includes(html, "问进度", "查更好方案", "查漏防偏");
  excludes(html, 'data-bubble-setting="modelOverride"');
  excludes(html, 'data-bubble-setting="backend"');
  const css = cssOf(h);
  includes(css, ".t3-comp-topbar"); ok(/t3-comp-topbar\{[^}]*50px/.test(css), "topbar must be 50px: " + (css.match(/t3-comp-topbar\{[^}]*\}/)?.[0] || ""));
  excludes(css, ".t3-comp-view-badge");
  eq(h.document.activeElement, bubbleInput(h), "opening the bubble focuses the private-chat input");
  fire(bubble(h), bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === "memory"));
  includes(bubble(h).innerHTML, "快速接手与交接包", "小人私有记忆");
  fire(bubble(h), bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === "chat"));
  const inp = bubbleInput(h); inp.value = "";
  bubble(h).dispatch("keydown", { target: inp, key: "Escape", isComposing: false, preventDefault() {} });
  await sleep();
  eq(bubble(h).innerHTML, "", "Esc on empty floating input closes back to the mascot");
  openBubble(h); await sleep();
  const outside = h.document.body.appendChild(h.document.createElement("div"));
  outside.dispatch ? outside.dispatch("click", { target: outside }) : null;
  events.fire("click", { target: outside }); await sleep();
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "outside click must not close the persistent floating workbench");
  bubbleAction(h, "open-armory"); await sleep();
  ok(bubble(h).querySelector('[data-armory-command="/scout"]'), "armory menu opened");
  events.fire("click", { target: outside }); await sleep();
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "outside click with armory menu still keeps workbench open");
  eq(bubble(h).querySelector('[data-armory-command="/scout"]'), null, "outside click closes only the armory menu");
  syntheticAction(h, "toggle-dock"); await sleep();
  events.fire("click", { target: outside }); await sleep();
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "outside click must not close the docked sidechat");
  bubbleAction(h, "close"); await sleep();
  eq(bubble(h).innerHTML, "", "explicit × still closes the docked sidechat");
  h.instance.dispose();
});

test("Wave2 topbar mode capsule uses strategy:apply setMode (0 brief:setMode, 0 config:set); model capsule uses session:apply (0 config:set)", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, revision: 2, mode: "stable", items: [], preferences: {}, ephemeral: false };
    if (a.endsWith("strategy:apply")) return { ok: true, revision: 3, mode: p.mode, items: [], preferences: {}, ephemeral: false };
    if (a.endsWith("session:apply")) return { ok: true, sessionRevision: 8, modelOverride: { backend: "muse-code", modelId: p.modelId, effort: "max" }, pendingL2: null, rounds: 0, grill: null };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), protocolVersion: 3, sessionRevision: 7, strategySummary: { mode: "stable", revision: 2 } };
    if (a.endsWith("status")) return { ...defaultRpc(a, p), protocolVersion: 3, schemaVersion: 3 };
    return defaultRpc(a, p);
  } });
  h.mountComposer(); h.instance = await mountPlugin(h); await sleep(30); openBubble(h); await sleep();
  const cfgBefore = rpcCalls(h, "config:set").length;
  navPage(h, "settings"); await sleep();
  const modeBtn = bubble(h).querySelectorAll('[data-bubble-action="strategy-mode-set"]').find(el => el.getAttribute("data-mode") === "active");
  ok(modeBtn, "inline settings mode button missing");
  bubble(h).dispatch("click", { target: modeBtn }); await sleep();
  const applies = rpcCalls(h, "strategy:apply");
  ok(applies.length >= 1, "mode capsule must call companion:strategy:apply");
  eq(applies.at(-1).op, "setMode"); eq(applies.at(-1).mode, "active"); eq(applies.at(-1).baseRevision, 2);
  eq(rpcCalls(h, "brief:setMode").length, 0);
  eq(rpcCalls(h, "config:set").length, cfgBefore, "mode capsule must never call config:set");
  navPage(h, "chat"); await sleep();
  eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null, "V6 retires bottom composer modelOverride capsule");
  h.instance.dispose();
});

test("Wave2 L2 pause bar sits outside scroll under topbar and sends only the execution text", async () => {
  const final = { type: "Final", schema_version: 3, verdict: "missing_items", text: "请核验并补齐缺口", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null };
  const { h, m, clicks } = await m8AutopilotHarness(final);
  await sleep(250);
  const html = bubble(h).innerHTML;
  includes(html, "t3-comp-l2-bar", "立即暂停");
  ok(html.indexOf("t3-comp-topbar") < html.indexOf("t3-comp-l2-bar") && html.indexOf("t3-comp-l2-bar") < html.indexOf("t3-comp-bubble-scroll"), "L2 bar must sit between topbar and scroll container");
  await sleep(4200);
  eq(clicks.send, 1); eq(m.calls.dispatch.at(-1).text, FILL_TEMPLATE);
  h.instance.dispose(); m.shell.remove();
});

test("Wave2 adversarial P0-01 raw schema and independent status/thread versions", async t => {
  const { hooks } = createHarness();
  for (const schema_version of [undefined, 2, "3"]) {
    const f = hooks.narrowFinalV3({ ...v3Execution, schema_version });
    eq(f.execution_intent, null); eq(f.schema_version, schema_version);
  }
  for (const opts of [{status:2}, {thread:0}, {thread:2}]) {
    const {h,m,clicks} = await m8AutopilotHarness(v3Execution, opts); t.after(()=>h.instance.dispose());
    excludes(bubble(h).innerHTML, "后自动发送给主 AI"); eq(m.calls.dispatch.length,0); eq(clicks.send,0);
  }
});

test("Wave2 adversarial P0-02 legacy drafts, invalid intent, pending permits and exhausted rounds cannot schedule", async t => {
  const legacy = {type:"Final",text:"自由文本",verdict:"missing_items",primary_action:{draft_prompt:"不能执行"}};
  for (const [final, opts] of [[legacy,{}],[{...legacy,schema_version:3,execution_intent:"toString"},{}],
    [v3Execution,{pending:{state:"sent_unknown"}}],[v3Execution,{pending:{state:"claimed"}}],[v3Execution,{rounds:5}]]) {
    const {h,m,clicks} = await m8AutopilotHarness(final,opts); t.after(()=>h.instance.dispose());
    excludes(bubble(h).innerHTML, "后自动发送给主 AI"); eq(m.calls.dispatch.length,0); eq(clicks.send,0);
    eq(rpcCalls(h,"session:apply").length,0);
  }
});

test("Wave2 adversarial P0 countdown downgrade, sequence change, absent UI, CAS failure and ambiguous send", async t => {
  const all = await Promise.all(["downgrade","advance","hidden","conflict","ambiguous","late","slowLedger","duringClaim","changedText","pending","limit"].map(async kind => {
    const opts = kind === "conflict" ? {apply:()=>({ok:false,code:"REVISION_CONFLICT"})} : {};
    const u = await m8AutopilotHarness(v3Execution,opts); const {h,m,sendBtn} = u; t.after(()=>h.instance.dispose());
    includes(bubble(h).innerHTML,"后自动发送给主 AI");
    if (kind === "hidden") bubble(h).innerHTML = "";
    if (kind === "ambiguous") m.shell.appendChild(h.document.createElement("button")).setAttribute("aria-label","Send message");
    if (kind === "changedText") {
      const dispatch = m.view.dispatch;
      m.view.dispatch = tr => { dispatch(tr); m.view.state.doc = makeDoc(tr._text+" ",false); };
    }
    if (kind === "duringClaim") opts.apply = async p => {
      if (p.op === "claimL2Attempt") { opts.thread = 2; click(h,"refresh"); await sleep(60); }
      return sessionAttempt(p);
    };
    if (kind === "late") {
      sendBtn.disabled = true;
      const dispatch = m.view.dispatch;
      m.view.dispatch = tr => { dispatch(tr); opts.thread = 2; click(h,"refresh"); setTimeout(()=>sendBtn.disabled=false,80); };
    }
    if (["downgrade","advance","slowLedger","pending","limit"].includes(kind)) {
      if (kind === "slowLedger") { opts.ledger = deferred(); t.after(()=>opts.ledger.resolve()); }
      if (kind === "advance") opts.seq = 11;
      else if (kind === "pending") opts.pending = {state:"sent_unknown"};
      else if (kind === "limit") opts.rounds = 5;
      else opts.thread = 2;
      click(h,"refresh"); await sleep(80); excludes(bubble(h).innerHTML,"后自动发送给主 AI");
    }
    return {kind,...u};
  }));
  await sleep(3700);
  for (const {kind,h,m,clicks} of all) {
    eq(clicks.send,0,kind);
    const ops = rpcCalls(h,"session:apply");
    if (["late","ambiguous","duringClaim","changedText"].includes(kind)) {
      if (kind === "duringClaim") eq(m.calls.dispatch.length,0,kind);
      eq(ops.at(-1)?.state,"sent_unknown",kind); eq(ops.length,2);
    } else { eq(m.calls.dispatch.length,0,kind); eq(ops.length,kind==="conflict"?1:0,kind); }
  }
});

for (const action of ["strategy-mode-toggle", "primary", "drawer"]) {
  test("Wave2 adversarial P1-02 stale scope blocks "+action, async t => {
    for (const remote of [false,true]) {
      const h = createHarness(), m = h.mountComposer(); h.instance = await mountPlugin(h); t.after(()=>h.instance.dispose());
      click(h,"analyze"); await sleep();
      w6bMoveSilently(h,remote);
      if (action === "primary") primary(h);
      else if (action === "drawer") click(h,"fill-draft");
      else syntheticAction(h,action);
      await sleep(30);
      eq(rpcCalls(h,"strategy:apply").length+rpcCalls(h,"session:apply").length,0);
      eq(m.calls.dispatch.length,0); ok(rpcCalls(h,remote?report:"thread:state").some(p=>p.threadId==="t-other"));
    }
  });
}

test("Wave2 adversarial P1-03 session CAS follows analysis and rewrite immediately", async t => {
  for (const op of ["analyze","rewrite-submit"]) {
    const h = await mounted((a,p)=> {
      if (a.endsWith("thread:state")) return {...defaultRpc(a,p),sessionRevision:7};
      if (a.endsWith(":analyze") || a.endsWith(":rewrite")) return {...defaultRpc(a,p),sessionRevision:8};
      return defaultRpc(a,p);
    }); t.after(()=>h.instance.dispose()); h.mountComposer(); input(h,"RewriteText","问题"); click(h,op); await sleep();
    eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null, op + " keeps V6 composer free of modelOverride");
    eq(rpcCalls(h, op === "analyze" ? "analyze" : "rewrite").length, 1);
  }
});

const manualFinal = text => ({ ...v3Execution, execution_intent:null, text:"回答"+text, suggested_reply:text, primary_action:null });
const ghostAt = h => h.document.getElementById("t3-hud-prompt-ghost");
function editDoc(m,text) { m.editor.state.doc=makeDoc(text,false); m.editorEl.dispatch("input",{target:m.editorEl}); }
function pressTab(m) { m.editorEl.dispatch("keydown",{key:"Tab",target:m.editorEl,preventDefault(){},stopImmediatePropagation(){}}); }
async function manualHarness(t) {
  const state = { text:"建议甲", sequence:5, phase:"idle" };
  const strategy = strategyFixture();
  const h = createHarness({rpcHandler:(a,p)=>{
    const r = defaultRpc(a,p);
    if (a.includes(":strategy:")) return strategy(a,p);
    if (a.endsWith(":analyze")) return {...r,analysis:manualFinal(state.text)};
    if (a.endsWith("chat:history") && state.history) return {ok:true,turns:state.history};
    if (a.endsWith("thread:state")) return {...r,sync:{...r.sync,sequence:state.sequence,state:state.phase},analyzedThrough:state.sequence};
    return r;
  }});
  const m = h.mountComposer(); h.instance = await mountPlugin(h); t.after(()=>h.instance.dispose());
  click(h,"analyze"); await sleep(); ok(ghostAt(h)); return {h,m,state};
}

test("Wave2 adversarial P1-04 suspended replacement and Tab use latest exchange", async t=>{
  const {h,m,state} = await manualHarness(t);
  editDoc(m,"正在编辑"); state.text="最新建议乙"; click(h,"analyze"); await sleep(); eq(ghostAt(h),null);
  editDoc(m,""); includes(ghostAt(h).textContent,state.text); pressTab(m); eq(m.calls.dispatch[0].text,state.text);
});

test("Wave2 adversarial P1-05 only main sends suspend, failure restores and progress confirms", async t=>{
  const {h,m,state} = await manualHarness(t);
  for (const fn of h.winListeners.keydown) fn({key:"Enter",target:bubbleInput(h)});
  ok(ghostAt(h),"unrelated Enter");
  const button = m.shell.appendChild(h.document.createElement("button")); button.setAttribute("aria-label","发送消息");
  button.click = () => {
    const event = {target:button, composedPath:()=>[button,m.shell,h.document.body,h.document]};
    m.shell.dispatch("click",event); button.dispatch("click",event);
  };
  const send = () => button.click();
  editDoc(m,"没发走"); send(); editDoc(m,""); eq(ghostAt(h),null); editDoc(m,"没发走");
  await sleep(1600); editDoc(m,""); ok(ghostAt(h),"failed send recovers after deletion");
  send(); state.sequence++; click(h,"refresh"); await sleep(1600); editDoc(m,""); eq(ghostAt(h),null);
});

test("Wave2 adversarial P1-06 migrate ghost to live editor and yield to native", async t=>{
  const {h,m} = await manualHarness(t);
  m.shell.remove(); const next=h.mountComposer(); click(h,"refresh"); await sleep(40);
  ok(ghostAt(h),"ghost moved"); pressTab(m); eq(m.calls.dispatch.length,0); pressTab(next); eq(next.calls.dispatch.length,1);
  editDoc(next,""); ok(ghostAt(h)); next.shell.appendChild(h.document.createElement("span")).setAttribute("data-prompt-suggestion","true");
  click(h,"refresh"); await sleep(30); eq(ghostAt(h),null);
});

test("Wave2 adversarial P1-07 drawer uses suggested_reply and memory mutations share strategy CAS", async t=>{
  const {h,m,state}=await manualHarness(t); includes(pane(h).innerHTML,"companion-fill-draft");
  click(h,"fill-draft"); eq(m.calls.dispatch[0]?.text,state.text);
  bubbleAction(h,"view-steward"); await sleep();
  eq(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'), null, "pin-claim retired: claim text must not auto-enter strategy from the bubble");
  const target = bubble(h).querySelector('[data-steward-rule-input="true"]'); target.value="新约定"; submitBubble(h,target); await sleep(40);
  bubbleAction(h,"steward-dismiss-rule"); await sleep(40);
  const ops=rpcCalls(h,"strategy:apply"); deep(ops.map(p=>[p.op,p.baseRevision]),[["add",2],["remove",3]]);
  eq(ops[0].item.text,"新约定"); ok(ops[1].id);
  eq(rpcCalls(h,"brief:promote").length+rpcCalls(h,"brief:dismiss").length,0);
});

test("Wave2 adversarial P0 exact whitelist mappings ignore all model prose", async t=>{
  await Promise.all([
    ["request_existing_verification","请补充运行与本次改动对应的既有验证并贴出真实结果。"],
    ["fill_missing_result",FILL_TEMPLATE],
    ["recheck_public_acceptance","请按本会话已公开的验收项逐条复核并贴出实测结论。"],
  ].map(async ([execution_intent,template])=>{
    const {h,m,clicks}=await m8AutopilotHarness({...v3Execution,execution_intent,suggested_reply:"模型建议",primary_action:{draft_prompt:"旧提示"}});
    t.after(()=>h.instance.dispose());
    includes(bubble(h).innerHTML,template,"后自动发送给主 AI");
    await sleep(3400);
    deep(m.calls.dispatch.map(d=>d.text),[template]); eq(clicks.send,1);
    const [claim,report]=rpcCalls(h,"session:apply");
    eq(claim.draftDigest,require("node:crypto").createHash("sha256").update(template).digest("hex"));
    eq(report.state,"confirmed");
  }));
});

test("Wave2 adversarial P1-04 newer persisted exchange invalidates suspended manual Tab", async t=>{
  const {h,m,state}=await manualHarness(t);
  editDoc(m,"还在编辑");
  state.history=[{id:19,role:"assistant",text:"另一轮问答",draftPrompt:"新草稿"}];
  click(h,"refresh"); await sleep(40); editDoc(m,""); pressTab(m);
  eq(ghostAt(h),null); eq(m.calls.dispatch.length,0);
});

test("Wave2 adversarial P1-05 host running confirms a pending send without sequence change", async t=>{
  const {h,m,state}=await manualHarness(t);
  editDoc(m,"建议甲"); // Wave4B: sending-pending starts from a filled (non-empty) composer, not empty-Enter
  m.editorEl.dispatch("keydown",{key:"Enter",target:m.editorEl});
  state.phase="running"; click(h,"refresh"); await sleep(40);
  state.phase="idle"; click(h,"refresh"); await sleep(1300); editDoc(m,""); pressTab(m);
  eq(ghostAt(h),null); eq(m.calls.dispatch.length,0);
});

// ---- Wave 2 R3: 4 Carbon R2 BLOCK adversarial regressions ----
test("Wave2 R3 BLOCK-1: L2 maxRounds=2 sends 2 continuous rounds after confirmed pendingL2, stops at round 3, rejects same-seq & sent_unknown", async t => {
  const VERIFY_TEMPLATE = "请补充运行与本次改动对应的既有验证并贴出真实结果。";
  let seq = 10, analyzedThrough = 5, sessionRevision = 7, rounds = 0, pendingL2 = null;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 2 } } };
    if (a.endsWith(":status")) return { ...defaultRpc(a, p), protocolVersion: 3 };
    if (a.endsWith("thread:state")) {
      await sleep(5);
      return {
        ...candidate(seq), analyzedThrough, protocolVersion: 3, sessionRevision, authGeneration: 4, pendingL2, rounds,
      };
    }
    if (a.endsWith(":analyze")) {
      analyzedThrough = seq;
      sessionRevision += 1;
      const analysis = seq === 10
        ? { type: "Final", schema_version: 3, verdict: "missing_items", text: "第一轮补结果", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null }
        : { type: "Final", schema_version: 3, verdict: "complete", text: "第" + seq + "轮补充验证", refs: [], decision_kind: "verify_risk", suggested_reply: null, execution_intent: "request_existing_verification", primary_action: null };
      return { ok: true, analysis, executionDraft: seq === 10 ? FILL_TEMPLATE : "请补充运行与本次改动对应的既有验证并贴出真实结果。", revision: 3, sessionRevision, rounds };
    }
    if (a.endsWith("session:apply")) {
      if (p.baseRevision !== sessionRevision) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "claimL2Attempt") {
        if (pendingL2 && (pendingL2.state !== "confirmed" || pendingL2.sourceSequence >= seq)) return { ok: false, code: "INVALID_PARAMS" };
        if (rounds >= 2) return { ok: false, code: "INVALID_PARAMS" };
        sessionRevision += 1;
        pendingL2 = { attemptId: p.attemptId, sourceSequence: p.sourceSequence, draftDigest: p.draftDigest, state: "claimed" };
        return { ok: true, sessionRevision, pendingL2, rounds, modelOverride: null, grill: null };
      }
      if (p.op === "reportL2Attempt") {
        if (!pendingL2 || pendingL2.attemptId !== p.attemptId) return { ok: false, code: "INVALID_PARAMS" };
        sessionRevision += 1;
        if (p.state === "confirmed") rounds += 1;
        pendingL2 = { ...pendingL2, state: p.state };
        return { ok: true, sessionRevision, pendingL2, rounds, modelOverride: null, grill: null };
      }
    }
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button");
  sendBtn.setAttribute("aria-label", "发送消息");
  sendBtn.click = () => { clicks.send += 1; m.view.state.doc = makeDoc("", false); };
  m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  // Round 1 (seq=10)
  await sleep(3600);
  eq(clicks.send, 1, "round 1 must send");
  eq(rounds, 1); eq(pendingL2.state, "confirmed"); eq(pendingL2.sourceSequence, 10);
  eq(m.calls.dispatch.at(-1).text, FILL_TEMPLATE);
  // Same-seq=10 must remain blocked even though pendingL2 is confirmed
  analyzedThrough = 9; click(h, "refresh"); await sleep(300);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "same sourceSequence=10 must not schedule");
  eq(clicks.send, 1);
  // Round 2 (seq=11) must claim and send despite persisted confirmed pendingL2{sourceSequence:10}
  seq = 11; analyzedThrough = 10; click(h, "refresh"); await sleep(3600);
  eq(clicks.send, 2, "round 2 must claim and send after confirmed pendingL2(seq=10)");
  eq(rounds, 2); eq(pendingL2.state, "confirmed"); eq(pendingL2.sourceSequence, 11);
  eq(m.calls.dispatch.at(-1).text, VERIFY_TEMPLATE);
  // Round 3 (seq=12) must stop because rounds === maxRounds (2)
  seq = 12; analyzedThrough = 11; click(h, "refresh"); await sleep(400);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "round 3 must stop at maxRounds=2");
  eq(clicks.send, 2);
  eq(rpcCalls(h, "session:apply").length, 4, "exact 2 claims + 2 reports across 2 rounds");

  // Also verify same-seq confirmed and sent_unknown both remain 0-send
  for (const pending of [
    { attemptId: "a-same", sourceSequence: 10, draftDigest: "0".repeat(64), state: "confirmed" },
    { attemptId: "a-unk", sourceSequence: 9, draftDigest: "0".repeat(64), state: "sent_unknown" },
  ]) {
    const u = await m8AutopilotHarness(v3Execution, { seq: 10, pending, rounds: 1 });
    t.after(() => { u.h.instance.dispose(); u.m.shell.remove(); });
    await sleep(250);
    excludes(bubble(u.h).innerHTML, "后自动发送给主 AI");
    eq(u.clicks.send, 0);
    eq(rpcCalls(u.h, "session:apply").length, 0);
  }
});

test("Wave2 R3 BLOCK-2: clicking .t3-comp-title-btn in !docked mode with document bubbling keeps bubble open and skips onDismiss", async t => {
  const h = createHarness(), events = trackDocument(h.document);
  h.ctx.titleSlot.id = "t3-hub-plugin-title-slot";
  h.document.body.appendChild(h.ctx.titleSlot);
  const m = h.mountComposer();
  h.instance = await mountPlugin(h); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  h.document.getElementById("t3-comp-mascot-host").hidden = false;
  const titleBtn = h.ctx.titleSlot.querySelector(".t3-comp-title-btn");
  ok(titleBtn, ".t3-comp-title-btn must be mounted");
  eq(bubble(h).innerHTML, "", "bubble starts closed");
  // 1) Real click with bubbling to document (if stopPropagation was not called)
  let stopped = false;
  const path = [titleBtn, h.ctx.titleSlot, h.document.body, h.document];
  const ev1 = { target: titleBtn, composedPath: () => path, stopPropagation() { stopped = true; } };
  titleBtn.dispatch("click", ev1);
  if (!stopped) events.fire("click", ev1);
  await sleep();
  eq(stopped, true, "mountTitleButton click must stopPropagation");
  includes(bubble(h).innerHTML, "t3-comp-topbar");
  // 2) Even if a click event from titleBtn or titleSlot reaches document onOutsideClick directly, it must stay exempt
  events.fire("click", { target: titleBtn, composedPath: () => path });
  await sleep();
  includes(bubble(h).innerHTML, "t3-comp-topbar");
  events.fire("click", { target: h.ctx.titleSlot, composedPath: () => [h.ctx.titleSlot, h.document.body, h.document] });
  await sleep();
  includes(bubble(h).innerHTML, "t3-comp-topbar");
  // 3) Clicking .t3-comp-title-btn a second time toggles bubble closed (no onDismiss during open/exempt clicks)
  const dismissedBefore = h.toasts.length;
  let stopped2 = false;
  const ev2 = { target: titleBtn, composedPath: () => path, stopPropagation() { stopped2 = true; } };
  titleBtn.dispatch("click", ev2);
  if (!stopped2) events.fire("click", ev2);
  await sleep();
  eq(stopped2, true);
  eq(bubble(h).innerHTML, "", "second click on .t3-comp-title-btn toggles bubble closed");
  eq(h.toasts.length, dismissedBefore);

  // 4) Direct verify: while an autopilot countdown is pending and bubble is floating, outside click on .t3-comp-title-btn does NOT fire onDismiss
  const u = await m8AutopilotHarness(v3Execution);
  const eventsU = trackDocument(u.h.document);
  u.h.ctx.titleSlot.id = "t3-hub-plugin-title-slot";
  u.h.document.body.appendChild(u.h.ctx.titleSlot);
  const titleBtnU = u.h.ctx.titleSlot.querySelector(".t3-comp-title-btn");
  t.after(() => { u.h.instance.dispose(); u.m.shell.remove(); });
  await sleep(200);
  includes(bubble(u.h).innerHTML, "后自动发送给主 AI");
  eventsU.fire("click", { target: titleBtnU, composedPath: () => [titleBtnU, u.h.ctx.titleSlot, u.h.document.body, u.h.document] });
  await sleep(50);
  includes(bubble(u.h).innerHTML, "后自动发送给主 AI");
  excludes(bubble(u.h).innerHTML, "已关闭提示");
});

test("Wave2 R3 BLOCK-3: non-empty & IME prewarmed B replaces suspended A; clear+Tab fills B with 0 RPC", async t => {
  let seq = 10, autoDraft = "旧自动候选A";
  const h = createHarness({ rpcHandler: (a, p) => a.endsWith("thread:state") ? {
    ...defaultRpc(a, p), protocolVersion: 3, supervising: true, supervisionLevel: "l1",
    sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 },
    analyzedThrough: seq, tabSuggestion: { sequence: seq, text: autoDraft },
  } : defaultRpc(a, p) });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await sleep(60);
  ok(ghostAt(h), "candidate A initially shown");
  includes(ghostAt(h).textContent, "旧自动候选A");
  // User starts typing -> A suspends
  editDoc(m, "正在打字草稿");
  eq(ghostAt(h), null, "ghost hidden while composer is non-empty");
  // New persisted candidate B arrives while composer is non-empty
  seq = 11; autoDraft = "新自动候选B";
  click(h, "refresh"); await sleep(80);
  eq(ghostAt(h), null, "must never inject ghost DOM into non-empty composer");
  const callsBeforeClear = h.calls.length;
  // User clears composer -> B resurrects (not A) with 0 extra RPC calls
  editDoc(m, "");
  eq(h.calls.length, callsBeforeClear, "restoring suspended candidate B must make 0 RPC calls");
  ok(ghostAt(h), "candidate B must appear after clearing composer");
  includes(ghostAt(h).textContent, "新自动候选B");
  excludes(ghostAt(h).textContent, "旧自动候选A");
  pressTab(m);
  eq(m.calls.dispatch.at(-1)?.text, "新自动候选B", "Tab must fill latest auto candidate B");

  // Part B: IME composition active while new auto candidate C arrives
  m.view.state.doc = makeDoc("", false);
  m.view.composing = true;
  m.editorEl.dispatch("compositionstart", { target: m.editorEl });
  eq(ghostAt(h), null, "ghost hidden during IME composition");
  seq = 12; autoDraft = "IME后自动候选C";
  click(h, "refresh"); await sleep(80);
  eq(ghostAt(h), null, "must never inject ghost DOM during IME composition");
  const callsBeforeImeEnd = h.calls.length;
  m.view.composing = false;
  m.editor.state.doc = makeDoc("", false);
  m.editorEl.dispatch("compositionend", { target: m.editorEl });
  eq(h.calls.length, callsBeforeImeEnd, "restoring IME suspended candidate C must make 0 RPC calls");
  ok(ghostAt(h), "candidate C must appear once IME ends with empty composer");
  includes(ghostAt(h).textContent, "IME后自动候选C");
  pressTab(m);
  eq(m.calls.dispatch.at(-1)?.text, "IME后自动候选C", "Tab must fill candidate C after IME");
});

test("Wave2 R3 BLOCK-4a: memory handoff & drawer refresh never call brief:refresh; use V3 strategy:apply(packHandoff) or brief:get", async t => {
  const strategy = strategyFixture(BRIEF, 2);
  const h = await mounted((a, p) => a.includes(":strategy:") ? strategy(a, p) : defaultRpc(a, p));
  const m = h.mountComposer(); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "rule-1"), "check rule-1"); await sleep();
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "rule-2"), "check rule-2"); await sleep();
  bubbleAction(h, "memory-pack-selected"); await sleep(60);
  eq(rpcCalls(h, "brief:refresh").length, 0, "memory handoff must never call retired companion:brief:refresh");
  const packCalls = rpcCalls(h, "strategy:apply").filter(p => p.op === "packHandoff");
  ok(packCalls.length >= 1, "memory handoff must call companion:strategy:apply(packHandoff)");
  eq(packCalls.at(-1).baseRevision, 2);
  deep(plain(packCalls.at(-1).ids), ["rule-1", "rule-2"]);
  eq(m.calls.dispatch.at(-1)?.text, "千万别动老数据\n报表页要清爽");

  click(h, "brief-refresh"); await sleep(60);
  eq(rpcCalls(h, "brief:refresh").length, 0, "drawer brief-refresh must never call retired companion:brief:refresh");
  ok(rpcCalls(h, "strategy:apply").filter(p => p.op === "packHandoff").length >= 2);
  click(h, "brief-copy"); await sleep();
  eq(h.copied.at(-1), "千万别动老数据\n报表页要清爽");

  // Fallback when strategyCard is empty: read-only brief:get, still 0 brief:refresh
  const hEmpty = await mounted();
  const mEmpty = hEmpty.mountComposer(); t.after(() => { hEmpty.instance.dispose(); mEmpty.shell.remove(); });
  openBubble(hEmpty); await sleep();
  click(hEmpty, "brief-refresh"); await sleep(60);
  click(hEmpty, "brief-copy"); await sleep();
  eq(rpcCalls(hEmpty, "brief:refresh").length, 0, "empty strategy fallback must never call brief:refresh");
  ok(rpcCalls(hEmpty, "brief:get").length >= 1, "empty strategy fallback reads companion:brief:get");
  eq(hEmpty.copied.at(-1), BRIEF_MARKDOWN);
});

test("Wave2 R3 BLOCK-4b: contract-fixtures returns PROTOCOL_RETIRED for retired brief actions and real packHandoff payload", () => {
  for (const retired of ["companion:brief:refresh", "companion:brief:setMode", "companion:brief:promote", "companion:brief:dismiss"]) {
    deep(defaultRpc(retired, {}), { ok: false, code: "PROTOCOL_RETIRED" }, retired + " must return PROTOCOL_RETIRED");
  }
  eq(defaultRpc("companion:brief:get", {}).ok, true);
  const packed = defaultRpc("companion:strategy:apply", { op: "packHandoff", baseRevision: 2, ids: ["rule-1", "rule-2"] });
  eq(packed.ok, true);
  eq(packed.revision, 2);
  ok(typeof packed.handoffPackage === "string" && packed.handoffPackage.length > 0, "packHandoff must return handoffPackage");
  eq(defaultRpc("companion:strategy:apply", { op: "packHandoff", baseRevision: 2, ids: [] }).ok, false);
});

// Wave 2 R4. Bundle the real factories in memory so races can be paused at the RPC
// boundary without publishing additional hooks on the production window.
const { createSessionRpc } = require("../hud-ui/src/companion/contract-fixtures.ts");
let r4Factories;
async function r4Session({ legacy = false, intercept } = {}) {
  if (!r4Factories) {
    const uiRequire = require("node:module").createRequire(path.join(REPO, "hud-ui/package.json"));
    const { outputFiles } = uiRequire("esbuild").buildSync({
      stdin: { resolveDir: path.join(REPO, "hud-ui/src/companion"), contents: `
        export { createCompanionClient } from "./companion-client";
        export { createSupervisionControls } from "./plugin-lifecycle";
        export { createL2Permit } from "./l2-permit";
      ` }, bundle: true, write: false, format: "iife", globalName: "factories", loader: { ".png": "empty", ".webp": "empty" },
    });
    r4Factories = vm.runInNewContext(outputFiles[0].text + "\nfactories", { crypto: require("node:crypto").webcrypto, TextEncoder });
  }
  const rpc = createSessionRpc({ legacy }), failures = [], noop = () => {};
  const h = createHarness({ rpcHandler: (a, p) => intercept?.(a, p, rpc) ?? rpc(a, p) });
  const hooks = { isDisposed: () => false, fail: e => failures.push(e.code), syncScope: noop,
    syncMascot: noop, renderPanes: noop, renderAll: noop, readRemoteProjection: () => null };
  const client = r4Factories.createCompanionClient(h.ctx, hooks);
  await Promise.all([client.loadModelsAndStatus(), client.loadSettings(), client.loadThread()]);
  const controls = r4Factories.createSupervisionControls({
    ...hooks, client, ctx: h.ctx, refs: {}, manualStoppedThreads: new Set(),
    stableThreadKey: () => "t1", scopeEventKey: () => "t1", maybeRunSupervision: noop,
    armAutopilot: noop, disarmAutopilot: noop, getAutopilot: () => null, getFlow: () => null,
  });
  const permit = r4Factories.createL2Permit(client, () => true), state = client.state;
  state.settings.supervision.l2AutoSendExperimental = true;
  state.lastFinal = v3Execution;
  const snapshot = () => [state.threadState.sessionRevision, state.threadState.authGeneration, state.threadState.supervising];
  const input = () => ({ schemaVersion: 3, sourceSequence: 5, executionIntent: v3Execution.execution_intent, executionDraft: FILL_TEMPLATE,
    authGeneration: state.threadState.authGeneration, supervising: true, l2AutoSendExperimental: true,
    verdict: "missing_items", rounds: 0, maxRounds: 2, protocolVersion: 3, draft: FILL_TEMPLATE });
  return { client, controls, permit, input, snapshot, h, failures, rpc };
}

test("Wave2 R4 T1 manual start advances model CAS to 4", async () => {
  const { client, controls, h, snapshot } = await r4Session();
  await controls.toggleSupervise(true);
  await client.setSessionModelOverride("muse-ember-1.0");
  deep(rpcCalls(h, "session:apply").map(p => [p.op, p.baseRevision]), [["setModelOverride", 4]]);
  deep(snapshot(), [5, 1, true]);
  await controls.toggleSupervise(false);
  deep(snapshot(), [6, 2, false]);
});

test("Wave2 R4 T2 auto start invalidates old candidate, fresh claim uses authorization 1", async () => {
  const { controls, permit, input, h } = await r4Session();
  const stale = input();
  await controls.maybeAutoSupervise();
  const m = h.mountComposer();
  const ctrl = h.hooks.createAutopilotController({ document: h.document, permit });
  const rejected = ctrl.evaluateAndSchedule(stale);
  eq(rejected.scheduled, false); eq(rejected.pausedReason, null); eq(ctrl.isHardStopped(), false);
  await assert.rejects(permit.claim(stale, () => true), /stale_candidate/);
  eq(rpcCalls(h, "session:apply").length, 0);
  const attempt = await permit.claim(input(), () => true);
  await permit.report(attempt, true);
  const [claim, report] = rpcCalls(h, "session:apply");
  deep([claim.op, claim.authGeneration, claim.baseRevision], ["claimL2Attempt", 1, 4]);
  deep([report.op, report.baseRevision], ["reportL2Attempt", 5]);
  ctrl.dispose();

  let tick;
  const revoked = h.hooks.createAutopilotController({
    document: h.document, countdownSecs: 0, later: fn => { tick = fn; return 1; },
    permit: { ...unitPermit, claim: async () => { throw Object.assign(new Error("revoked"), { code: "INVALID_PARAMS" }); } },
  });
  eq(revoked.evaluateAndSchedule(input()).scheduled, true); tick(); await flushRpc();
  eq(revoked.isPending(), false); eq(revoked.isHardStopped(), false); eq(revoked.getState().pausedReason, null);
  eq(m.calls.dispatch.length, 0); revoked.dispose();
});

test("Wave2 R4 T3 config rearm after daemon restart refreshes both counters independently of save success", async () => {
  let rejectStart = false;
  const { client, controls, rpc, snapshot, failures } = await r4Session({
    intercept: a => rejectStart && a.endsWith("supervise:start") ? { ok: false, code: "COMPANION_UNAVAILABLE" } : undefined,
  });
  await controls.maybeAutoSupervise(); rpc.restart();
  const saved = await client.saveSettings({ livelyMotion: false });
  deep(snapshot(), [5, 2, true]); eq(saved, true);
  rejectStart = true;
  eq(await client.saveSettings({ livelyMotion: true }), true);
  deep(snapshot(), [5, 2, false]); deep(failures, ["COMPANION_UNAVAILABLE"]);
});

test("Wave2 R4 T4 delayed thread snapshot cannot roll back supervision or session metadata", async () => {
  const gate = deferred();
  let delay = false;
  const { client, controls, snapshot } = await r4Session({ intercept(a, p, rpc) {
    if (delay && a.endsWith("thread:state")) { const old = rpc(a, p); return gate.promise.then(() => old); }
  } });
  delay = true;
  const read = client.loadThread();
  await controls.toggleSupervise(true);
  gate.resolve(); await read;
  deep(snapshot(), [4, 1, true]); eq(client.state.sessionMeta.sessionRevision, 4);
});

test("Wave2 R4 T5 model queues behind in-flight start, grill keeps its original CAS", async t => {
  const gate = deferred();
  const { client, controls, h } = await r4Session({ intercept(a, p, rpc) {
    if (a.endsWith("supervise:start")) return gate.promise.then(() => rpc(a, p));
  } });
  const start = controls.toggleSupervise(true); await flushRpc();
  const model = client.setSessionModelOverride("muse-ember-1.0");
  const grill = client.applyGrill({ op: "start" }).catch(e => e.code);
  await flushRpc();
  const early = rpcCalls(h, "session:apply").length + rpcCalls(h, "grill:apply").length;
  gate.resolve(); await Promise.all([start, model]);
  eq(early, 0); eq(rpcCalls(h, "session:apply")[0].baseRevision, 4);
  eq(await grill, "REVISION_CONFLICT"); eq(rpcCalls(h, "grill:apply")[0].baseRevision, 3);

  const held = deferred(); let block = false;
  const { h: ui } = await r4Settings(t, { intercept(a, p, rpc) {
    if (block && a.endsWith("supervise:start")) return held.promise.then(() => rpc(a, p));
  } });
  block = true;
  click(ui, "supervise-start"); await flushRpc();
  eq(bubble(ui).querySelector('[data-bubble-setting="modelOverride"]'), null);
  held.resolve(); await flushRpc();
});

test("Wave2 R4 T6 legacy supervise blocks claims without RPC until next thread load", async () => {
  const { client, controls, permit, input, h, snapshot } = await r4Session({ legacy: true });
  const mark = h.calls.length;
  await controls.toggleSupervise(true);
  eq(permit.valid(input()), false);
  await assert.rejects(permit.claim(input(), () => true), /stale_candidate/);
  deep(h.calls.slice(mark).map(c => c.action), ["companion:supervise:start"]);
  deep(snapshot(), [3, -1, true]);
  await client.loadThread();
  deep(snapshot(), [4, 1, true]); eq(permit.valid(input()), true);
});

async function r4Settings(t, { context, muted, started, intercept } = {}) {
  const rpc = createSessionRpc();
  if (started) rpc("companion:supervise:start");
  const h = createHarness({ context, rpcHandler: (a, p) => {
    if (muted && a.endsWith("thread:state")) return { ...rpc(a, p), muted: true };
    return intercept?.(a, p, rpc) ?? rpc(a, p);
  } });
  if (context?.remote) h.hooks.readRemoteProjection = () => fakeRemotePayload();
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  if (!started && !context?.remote && !muted) { click(h, "supervise-stop"); await flushRpc(); }
  if (!bubble(h).innerHTML) openBubble(h);
  const el = pane(h, true), checkbox = () => el.querySelector('[name="companionL2Experimental"]');
  const set = checked => {
    const target = checkbox(); ok(target); target.focus(); target.checked = checked;
    eq(h.actions.change({ target }), true);
  };
  const mark = h.calls.length;
  const writes = () => h.calls.slice(mark).filter(c => /:(config:set|supervise:start)$/.test(c.action)).map(c => c.action);
  return { h, set, checkbox, writes };
}
test("Wave2 R4 T7 local settings checkbox commits before starting supervision and shows L2 bar immediately", async t => {
  const { h, set, checkbox, writes } = await r4Settings(t);
  set(true); await flushRpc();
  deep(writes(), ["companion:config:set", "companion:supervise:start"]);
  eq(checkbox().checked, true); includes(bubble(h).innerHTML, "t3-comp-l2-bar", "立即暂停");
});

test("Wave2 R4 T8 unchecking cancels countdown before save, remains disarmed on save failure", async t => {
  const gate = deferred(); t.after(() => gate.resolve());
  let activeAtSave;
  const { h, set, checkbox } = await r4Settings(t, { started: true, intercept(a, p, rpc) {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { ...SETTINGS.supervision, l2AutoSendExperimental: true } } };
    if (a.endsWith("thread:state")) return { ...rpc(a, p), ...candidate(10) };
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, sessionRevision: 5 };
    if (a.endsWith("config:set")) {
      activeAtSave = bubble(h).innerHTML.includes("后自动发送给主 AI");
      return gate.promise.then(() => ({ ok: false, code: "COMPANION_UNAVAILABLE" }));
    }
  } });
  includes(bubble(h).innerHTML, "后自动发送给主 AI"); eq(checkbox().checked, true);
  set(false); excludes(bubble(h).innerHTML, "后自动发送给主 AI", "t3-comp-l2-bar");
  await flushRpc(); eq(activeAtSave, false); eq(rpcCalls(h, "config:set")[0].config.supervision.l2AutoSendExperimental, false);
  gate.resolve(); await flushRpc();
  excludes(bubble(h).innerHTML, "t3-comp-l2-bar"); eq(checkbox().checked, false);
  eq(rpcCalls(h, "session:apply").length, 0);
});

test("Wave2 R4 T9 failed enable resets focused checkbox without arming or starting", async t => {
  const { h, set, checkbox, writes } = await r4Settings(t, {
    intercept: a => a.endsWith("config:set") ? { ok: false, code: "COMPANION_UNAVAILABLE" } : undefined,
  });
  set(true); await flushRpc();
  deep(writes(), ["companion:config:set"]); eq(checkbox().checked, false);
  excludes(bubble(h).innerHTML, "t3-comp-l2-bar");
  syntheticAction(h, "mode-assist"); await flushRpc();
  deep(writes(), ["companion:config:set", "companion:config:set"]);

  let fail = false;
  const start = await r4Settings(t, { intercept: a => fail && a.endsWith("supervise:start") ? { ok: false, code: "COMPANION_UNAVAILABLE" } : undefined });
  fail = true; start.set(true); await flushRpc();
  deep(start.writes(), ["companion:config:set", "companion:supervise:start"]);
  eq(start.checkbox().checked, false); excludes(bubble(start.h).innerHTML, "t3-comp-l2-bar");
  const legacy = await r4Settings(t, { intercept: (a, p, rpc) => a.endsWith("thread:state") ? { ...rpc(a, p), protocolVersion: 2 } : undefined });
  legacy.set(true); await flushRpc();
  deep(legacy.writes(), []); eq(legacy.checkbox().checked, false); ok(legacy.h.toasts.length);
});

for (const [number, opts] of [[10, { context: remote }], [11, { muted: true }]]) {
  test("Wave2 R4 T" + number + " rejects " + (opts.muted ? "muted" : "remote") + " enable without either write", async t => {
    const { h, set, writes, checkbox } = await r4Settings(t, opts);
    set(true); await flushRpc();
    deep(writes(), []); eq(checkbox().checked, false); ok(h.toasts.length);
    excludes(bubble(h).innerHTML, "t3-comp-l2-bar");
  });
}

test("Wave2 R4 T12 switching threads during save cannot arm the destination", async t => {
  const gate = deferred(); t.after(() => gate.resolve());
  const { h, set, checkbox } = await r4Settings(t, { intercept(a, p, rpc) {
    if (a.endsWith("config:set")) return gate.promise.then(() => rpc(a, p));
  } });
  set(true); await flushRpc(); eq(rpcCalls(h, "config:set").length, 1);
  local(h, "t2"); await flushRpc();
  const before = rpcCalls(h, "supervise:start").length;
  gate.resolve(); await flushRpc(); openBubble(h);
  eq(rpcCalls(h, "supervise:start").length, before);
  eq(checkbox().checked, false); excludes(bubble(h).innerHTML, "t3-comp-l2-bar");

  // Also switch before the queued enable gets its turn in the global config FIFO.
  const first = deferred(); t.after(() => first.resolve());
  const queued = await r4Settings(t, { intercept(a, p, rpc) {
    if (a.endsWith("config:set") && "livelyMotion" in p.config) return first.promise.then(() => rpc(a, p));
  } });
  change(queued.h, "Lively", "", false); queued.set(true); await flushRpc();
  local(queued.h, "t2"); await flushRpc();
  const starts = rpcCalls(queued.h, "supervise:start").length;
  first.resolve(); await flushRpc();
  eq(rpcCalls(queued.h, "config:set").length, 2);
  eq(rpcCalls(queued.h, "supervise:start").length, starts, "queued save must not rearm the destination");
  eq(queued.checkbox().checked, false);
});

test("Wave2 R4 T13 rapid on/off never rearms on late enable, last persisted intent is false", async t => {
  const enable = deferred(), disable = deferred(), saved = [];
  t.after(() => { enable.resolve(); disable.resolve(); });
  const { h, set, checkbox } = await r4Settings(t, { started: true, intercept(a, p, rpc) {
    if (a.endsWith("config:set")) {
      const value = p.config.supervision.l2AutoSendExperimental;
      return (value ? enable : disable).promise.then(() => { saved.push(value); return rpc(a, p); });
    }
  } });
  set(true); set(false); await flushRpc(); eq(rpcCalls(h, "config:set").length, 1);
  enable.resolve(); await flushRpc(); deep(saved, [true]); eq(rpcCalls(h, "config:set").length, 2);
  excludes(bubble(h).innerHTML, "t3-comp-l2-bar");
  disable.resolve(); await flushRpc(); deep(saved, [true, false]);
  eq(checkbox().checked, false); excludes(bubble(h).innerHTML, "t3-comp-l2-bar");
});

// ---- Wave 2 R4-patch: late old thread:state must not roll back newer session meta ----
test("Wave2 R4-patch: late old thread:state must not roll back newer pendingL2 a2 to a1 and must not misreport sent_unknown", async () => {
  const gate = deferred();
  let mode = "live", a1Pending = null;
  const { client, controls, permit, input, h } = await r4Session({ intercept(a, p, rpc) {
    if (mode === "old" && a.endsWith("thread:state")) {
      const live = rpc(a, p);
      const old = { ...live, sessionRevision: 6, authGeneration: 1, pendingL2: a1Pending, sync: { ...live.sync, sequence: 5 } };
      return gate.promise.then(() => old);
    }
  } });
  const state = client.state;
  await controls.toggleSupervise(true);
  // Round 1: claim + confirm a1 (sourceSequence 5).
  const round1 = await permit.claim(input(), () => true);
  const a1 = round1.attemptId;
  await permit.report(round1, true);
  a1Pending = { ...state.threadState.pendingL2 };
  eq(a1Pending.attemptId, a1); eq(a1Pending.state, "confirmed"); eq(a1Pending.sourceSequence, 5);
  eq(state.sessionMeta.sessionRevision, 6);
  // Round 2: claim a2 on the next sequence; this advances sessionRevision to 7.
  state.threadState = { ...state.threadState, sync: { ...state.threadState.sync, sequence: 6 } };
  const input2 = { ...input(), sourceSequence: 6 };
  const round2 = await permit.claim(input2, () => true);
  const a2 = round2.attemptId;
  eq(state.threadState.pendingL2.attemptId, a2); eq(state.threadState.pendingL2.state, "claimed");
  eq(state.sessionMeta.sessionRevision, 7);
  // A delayed old thread:state (sessionRevision 6, pendingL2 still a1) now arrives.
  mode = "old";
  const read = client.loadThread();
  await flushRpc(); await flushRpc();
  gate.resolve(); await read;
  eq(state.threadState.sessionRevision, 7);
  eq(state.threadState.pendingL2.attemptId, a2, "late old thread:state must not overwrite newer pendingL2 a2 with a1");
  eq(state.threadState.pendingL2.state, "claimed");
  // Round 2 is not mis-killed: it still reports confirmed, never sent_unknown.
  await permit.report(round2, true);
  eq(state.threadState.pendingL2.attemptId, a2); eq(state.threadState.pendingL2.state, "confirmed");
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "reportL2Attempt" && p.state === "sent_unknown").length, 0);
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "reportL2Attempt").at(-1).state, "confirmed");
});

test("Wave2 R4-patch: late old thread:state must not clear authGeneration -1 fail-closed until a fresh snapshot arrives", async () => {
  const gate = deferred();
  let mode = "live";
  const { client, controls, permit, input, h, snapshot } = await r4Session({ legacy: true, intercept(a, p, rpc) {
    if (a.endsWith(":analyze")) return { ...rpc(a, p), sessionRevision: 4 };
    if (a.endsWith(":rewrite")) return { ...rpc(a, p), sessionRevision: 5 };
    if (a.endsWith("thread:state") && mode === "old") {
      const live = rpc(a, p);
      const old = { ...live, sessionRevision: 3, authGeneration: 0, pendingL2: null };
      return gate.promise.then(() => old);
    }
    if (a.endsWith("thread:state") && mode === "fresh") return { ...rpc(a, p), sessionRevision: 5, authGeneration: 1 };
  } });
  const state = client.state;
  await controls.toggleSupervise(true);
  deep(snapshot(), [3, -1, true]);
  eq(permit.valid(input()), false);
  // analyze/rewrite advance sessionRevision but must keep the -1 fail-closed auth.
  await client.callRpc("companion:analyze", { text: "advance" });
  deep(snapshot(), [4, -1, true]);
  await client.callRpc("companion:rewrite", { text: "advance" });
  deep(snapshot(), [5, -1, true]);
  eq(state.sessionMeta.sessionRevision, 5);
  // Delayed old thread:state (sessionRevision 3 < 5, authGeneration 0) must not clear -1.
  mode = "old";
  const read = client.loadThread();
  await flushRpc(); await flushRpc();
  gate.resolve(); await read;
  eq(state.threadState.authGeneration, -1, "late old thread:state must not clear authGeneration -1");
  deep(snapshot(), [5, -1, true]);
  eq(permit.valid(input()), false);
  await assert.rejects(permit.claim(input(), () => true), /stale_candidate/);
  eq(rpcCalls(h, "session:apply").length, 0, "fail-closed claim must issue 0 session:apply RPCs");
  // Only a fresh snapshot (sessionRevision >= sessionMeta) clears -1.
  mode = "fresh";
  await client.loadThread();
  deep(snapshot(), [5, 1, true]);
  eq(permit.valid(input()), true);
});

// ---- Wave 3B: inline grill card (single expanded), approvalId idempotency, three-layer memory book ----
const W3B_SPEC = { goal: "两周内上线邮箱登录", invariants: ["不存明文密码"], nonGoals: ["不做微信登录"], contract: "POST /auth/email", acceptance: ["验证码 5 分钟过期"], digest: "digest-abc" };
const w3bGrill = (over = {}) => ({ step: "idle", grillRevision: 7, reframe: null, currentQuestion: null, decisions: [], spec: null, approvalId: null, approvedSpecDigest: null, approvedRevision: null, handoffPackage: null, ...over });
const W3B_Q = { id: "q2", index: 2, total: 3, question: "登录方式选哪种？", allowCustom: true, options: [{ id: "o1", label: "邮箱验证码", tradeOff: "省事但多一步", recommended: true }, { id: "o2", label: "手机号短信", tradeOff: "需要短信成本", recommended: false }] };
const W3B_DEC1 = { questionId: "q1", question: "先做哪个端？", choiceId: "a1", label: "先做 Web", customText: null };
function w3bBtn(h, action, attr, val) { return bubble(h).querySelectorAll(`[data-bubble-action="${action}"]`).find(e => !attr || e.getAttribute(attr) === val) || null; }
function w3bClick(h, el, label) { ok(el, "missing clickable " + (label || "")); bubble(h).dispatch("click", { target: el }); }
const w3bCardCount = h => (bubble(h).innerHTML.match(/t3-comp-grill-card/g) || []).length;
const w3bFoldCount = h => (bubble(h).innerHTML.match(/t3-comp-grill-folded"/g) || []).length;

test("Wave3B-1: question state = exactly 1 expanded card, decisions folded to 1-line rows, edit/back invalidate spec", async () => {
  let sessionRev = 3, grillAnalyzeCount = 0;
  let lastAnswerDec = { questionId: "q2", question: W3B_Q.question, choiceId: "o1", label: "邮箱验证码", customText: null };
  let grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1] });
  const h = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), sessionRevision: sessionRev, grill: grillState };
    if (a.endsWith("grill:apply")) {
      if (p.op === "editDecision") grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [] });
      else if (p.op === "answer") {
        lastAnswerDec = { questionId: "q2", question: W3B_Q.question, choiceId: p.choiceId ?? null, label: p.label ?? "", customText: p.customText ?? null };
        grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1, lastAnswerDec], spec: null, grillRevision: 8 });
      } else if (p.op === "back") grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 9 });
      return { ok: true, sessionRevision: ++sessionRev, grill: grillState };
    }
    if (a.endsWith("analyze") && p.intent === "grill") {
      grillAnalyzeCount++;
      if (grillAnalyzeCount === 1) grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [] });
      else if (grillAnalyzeCount === 2) grillState = w3bGrill({ step: "review", currentQuestion: W3B_Q, decisions: [W3B_DEC1, lastAnswerDec], spec: W3B_SPEC, grillRevision: 8 });
      else grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 9 });
      return {
        ok: true,
        analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "拍板引导正文", refs: [], decision_kind: "ask_decision", suggested_reply: null, execution_intent: null, primary_action: null },
        revision: 3,
        sessionRevision: ++sessionRev,
        rounds: 1,
        grill: grillState,
      };
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  eq(w3bCardCount(h), 1, "at most one expanded grill card on screen");
  eq(w3bFoldCount(h), 1, "past decision folded into one row");
  eq(bubble(h).querySelectorAll('[data-bubble-action="grill-answer"]').length, 2);
  includes(bubble(h).innerHTML, "2/3", "登录方式选哪种？", "邮箱验证码", "推荐", "省事但多一步", "先做 Web", 'data-bubble-action="grill-edit-decision"', "直接快答");
  // editDecision folds back, carries question id + CAS revisions, and triggers grill re-confirm analyze
  const analyzeBeforeEdit = rpcCalls(h, "analyze").length;
  w3bClick(h, w3bBtn(h, "grill-edit-decision"), "edit decision");
  await sleep(100);
  const edit = rpcCalls(h, "grill:apply").at(-1);
  eq(edit.op, "editDecision"); eq(edit.questionId, "q1"); eq(edit.baseRevision, 3);
  eq(rpcCalls(h, "analyze").length, analyzeBeforeEdit + 1, "editDecision must trigger grill analyze");
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "grill");
  includes(rpcCalls(h, "analyze").at(-1).text, "重新确认");
  eq(w3bFoldCount(h), 0, "edited decision removed from folded rows");
  eq(w3bCardCount(h), 1);
  // answer keeps step=question in grill:apply and advances to review SPEC via follow-up grill analyze
  const analyzeBeforeAnswer = rpcCalls(h, "analyze").length;
  w3bClick(h, w3bBtn(h, "grill-answer", "data-choice-id", "o1"), "answer o1");
  await sleep(100);
  const ans = rpcCalls(h, "grill:apply").at(-1);
  eq(ans.op, "answer"); eq(ans.choiceId, "o1"); eq(ans.questionId, "q2"); eq(ans.grillRevision, 7);
  eq(rpcCalls(h, "analyze").length, analyzeBeforeAnswer + 1, "answer must trigger follow-up grill analyze");
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "grill");
  eq(w3bFoldCount(h), 2);
  eq(w3bCardCount(h), 1);
  includes(bubble(h).innerHTML, "两周内上线邮箱登录", "不存明文密码", "不做微信登录", "拍板开工 → 填入主框", "返回修改");
  // back returns to the question via grill:apply + grill analyze and the spec disappears
  const analyzeBeforeBack = rpcCalls(h, "analyze").length;
  bubbleAction(h, "grill-back"); await sleep(100);
  eq(rpcCalls(h, "grill:apply").at(-1).op, "back");
  eq(rpcCalls(h, "analyze").length, analyzeBeforeBack + 1, "back must trigger follow-up grill analyze");
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "grill");
  includes(rpcCalls(h, "analyze").at(-1).text, "重新确认");
  includes(bubble(h).innerHTML, "登录方式选哪种？");
  excludes(bubble(h).innerHTML, "两周内上线邮箱登录");
  eq(w3bCardCount(h), 1);
});

test("Wave3B-2: approve double-click locked in flight; timeout retry reuses approvalId and idempotentReplay fills once, never sends", async () => {
  const gate = deferred(); let approveCalls = 0;
  const reviewGrill = w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [W3B_DEC1] });
  const h = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: reviewGrill };
    if (a.endsWith("grill:apply") && p.op === "approve") {
      approveCalls++;
      if (approveCalls === 1) return gate.promise.then(() => { throw Object.assign(new Error("timeout"), { code: "DEADLINE_EXCEEDED" }); });
      return { ok: true, idempotentReplay: true, sessionRevision: 9, approvedRevision: 3, approvedSpecDigest: "digest-abc", approvalId: p.approvalId, handoffPackage: "#3 拍板交底包",
        grill: w3bGrill({ step: "package_ready", spec: W3B_SPEC, approvalId: p.approvalId, approvedSpecDigest: "digest-abc", approvedRevision: 3, handoffPackage: "#3 拍板交底包" }),
        strategyCard: { revision: 3, mode: "stable", items: [{ id: "grill-s1", kind: "spec", text: "两周内上线邮箱登录", source: "grill_approved" }], preferences: {}, ephemeral: false } };
    }
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  const analyzeBefore = rpcCalls(h, "analyze").length;
  bubbleAction(h, "grill-approve"); await sleep(40);
  w3bClick(h, w3bBtn(h, "grill-approve"), "second approve while in flight");
  await sleep(30);
  eq(approveCalls, 1, "double-click must not issue a second approve while the first is in flight");
  gate.resolve(); await sleep(100);
  eq(approveCalls, 1);
  includes(bubble(h).innerHTML, "小助手思考超时了");
  bubbleAction(h, "grill-approve"); await sleep(100);
  eq(approveCalls, 2);
  const [first, second] = rpcCalls(h, "grill:apply");
  ok(first.approvalId && first.approvalId === second.approvalId, "retry after timeout must reuse the same approvalId: " + first.approvalId + " vs " + second.approvalId);
  eq(first.approvedSpecDigest, "digest-abc"); eq(first.projectBaseRevision, 2); eq(first.grillRevision, 7);
  eq(comp.calls.dispatch.length, 1); eq(comp.calls.dispatch[0].text, "#3 拍板交底包");
  eq(rpcCalls(h, "analyze").length, analyzeBefore, "approve fill must never trigger a send/analyze");
  includes(bubble(h).innerHTML, "已拍板并记入项目战略卡");
});

test("Wave3B-3: approve with a non-empty main composer never overwrites; degrades to copy + preview card, zero sends", async () => {
  const reviewGrill = w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [W3B_DEC1] });
  const h = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: reviewGrill };
    if (a.endsWith("grill:apply") && p.op === "approve") return { ok: true, sessionRevision: 9, approvedRevision: 3, approvedSpecDigest: "digest-abc", approvalId: p.approvalId, handoffPackage: "#3 拍板交底包不覆盖",
      grill: w3bGrill({ step: "package_ready", spec: W3B_SPEC, handoffPackage: "#3 拍板交底包不覆盖" }),
      strategyCard: { revision: 3, mode: "stable", items: [], preferences: {}, ephemeral: false } };
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer({ editorOpts: { text: "用户原稿".repeat(50) } });
  openBubble(h); await sleep(60);
  const analyzeBefore = rpcCalls(h, "analyze").length;
  bubbleAction(h, "grill-approve"); await sleep(100);
  eq(comp.calls.dispatch.length, 0, "300-char composer text must stay untouched");
  ok(h.copied.some(t => t.includes("#3 拍板交底包不覆盖")), "package falls back to clipboard");
  includes(bubble(h).innerHTML, "输入框里已经有字了", "#3 拍板交底包不覆盖");
  eq(rpcCalls(h, "analyze").length, analyzeBefore, "no L2/send on the non-empty fallback path");
});

test("Wave3B-4: late strategy response after project switch is dropped and never pollutes the new project", async () => {
  const gate = deferred();
  const cardA = { revision: 2, mode: "stable", items: [{ id: "a1", kind: "redline", text: "A项目红线", source: "manual" }], preferences: {}, ephemeral: false };
  const cardB = { revision: 5, mode: "stable", items: [{ id: "b1", kind: "redline", text: "B项目红线", source: "manual" }], preferences: {}, ephemeral: false };
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, ...(p.threadId === "t-other" ? cardB : cardA) };
    if (a.endsWith("strategy:apply")) return gate.promise.then(() => ({ ok: true, revision: 3, mode: "stable", items: [...cardA.items, { id: "a2", kind: "redline", text: "A迟到红线", source: "manual" }], preferences: {}, ephemeral: false }));
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(40);
  includes(bubble(h).innerHTML, "A项目红线");
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input in project A");
  inp.value = "A迟到红线"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(40);
  eq(rpcCalls(h, "strategy:apply").length, 1); eq(rpcCalls(h, "strategy:apply")[0].threadId, "t1");
  local(h, "t-other"); await sleep(120);
  gate.resolve(); await sleep(150);
  ensureBubbleOpen(h); await sleep(40);
  bubbleAction(h, "view-steward"); await sleep(60);
  includes(bubble(h).innerHTML, "B项目红线");
  excludes(bubble(h).innerHTML, "A迟到红线", "A项目红线");
  ok(!h.toasts.some(t => t.includes("已记入")), "late A success must not toast into project B");
});

test("Wave3B-5: three-layer memory book CRUD with baseRevision, checked packHandoff fill, privacy lock, zero red-dot flow", async () => {
  let rev = 2;
  let items = [
    { id: "s1", kind: "spec", text: "已拍板登录SPEC", source: "grill_approved" },
    { id: "s2", kind: "redline", text: "绝不推main", source: "manual" },
    { id: "s3", kind: "goal", text: "两周上线", source: "legacy_confirmed" },
  ];
  const h = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), workingState: { goal: "上线邮箱登录", decisions: "先做 Web", constraints: "两周内完成", openQuestion: "短信通道要不要", nextStep: "先写验证码" }, lockedConstraints: ["宿主锁死：不准推 main"] };
    if (a.endsWith("strategy:get")) return { ok: true, revision: rev, mode: "stable", items, preferences: {}, ephemeral: false };
    if (a.endsWith("strategy:apply")) {
      if (p.op === "packHandoff") return p.baseRevision === rev ? { ok: true, revision: rev, handoffPackage: "打包交底：绝不推main" } : { ok: false, code: "REVISION_CONFLICT" };
      if (p.baseRevision !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "add") { items = [...items, { id: "manual-" + (rev + 1), kind: p.item.kind ?? "redline", text: p.item.text, source: "manual" }]; rev++; }
      else if (p.op === "update") { items = items.map(i => i.id === p.item.id ? { ...i, text: p.item.text } : i); rev++; }
      else if (p.op === "remove") { items = items.filter(i => i.id !== p.id); rev++; }
      return { ok: true, revision: rev, mode: "stable", items, preferences: {}, ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  const book = bubble(h).innerHTML;
  includes(book, "🔒 小人独立记忆 · 主会话默认 0 可见", "第 1 层 · 项目战略卡", "🛡️ 稳定", "已拍板 SPEC", "历史确认",
    "第 2 层 · 当前会话工作态", "上线邮箱登录", "先做 Web", "两周内完成", "短信通道要不要", "先写验证码", "宿主锁死红线", "清空私聊不解除",
    "第 3 层 · 监工观察", "导出按钮还没测通", "打包勾选项填入主框");
  excludes(book, "steward-pin-claim", "steward-pin-all", "steward-forget-claim", "一键全部钉进项目", "本会话已自动记下");
  ok(!book.includes("第 3 层 · 监工观察（"), "layer 3 carries no numeric red-dot count");
  ok(!book.includes("t3-comp-view-badge"), "no numeric badge anywhere in the book");
  // add with CAS baseRevision
  let inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "layer-1 add input");
  inp.value = "新增偏好XYZ"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(80);
  deep(rpcCalls(h, "strategy:apply").map(p => [p.op, p.baseRevision]), [["add", 2]]);
  eq(rpcCalls(h, "strategy:apply").at(-1).item.text, "新增偏好XYZ");
  // inline edit with CAS update
  w3bClick(h, w3bBtn(h, "memory-edit-rule", "data-rule-id", "s2"), "edit s2");
  await sleep(40);
  const editInp = bubble(h).querySelector('[data-memory-edit-input="true"]'); ok(editInp, "inline edit input");
  editInp.value = "绝不推main含预览环境"; bubble(h).dispatch("input", { target: editInp });
  w3bClick(h, w3bBtn(h, "memory-save-rule"), "save edit");
  await sleep(80);
  const upd = rpcCalls(h, "strategy:apply").at(-1);
  eq(upd.op, "update"); eq(upd.baseRevision, 3); eq(upd.item.id, "s2"); eq(upd.item.text, "绝不推main含预览环境");
  // remove with CAS
  w3bClick(h, w3bBtn(h, "steward-dismiss-rule", "data-rule-id", "s3"), "remove s3");
  await sleep(80);
  const rem = rpcCalls(h, "strategy:apply").at(-1);
  eq(rem.op, "remove"); eq(rem.id, "s3"); eq(rem.baseRevision, 4);
  // check one item and pack it into the main composer (no revision bump, no send)
  const analyzeBefore = rpcCalls(h, "analyze").length;
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "s2"), "check s2");
  await sleep(40);
  bubbleAction(h, "memory-pack-selected"); await sleep(100);
  const pack = rpcCalls(h, "strategy:apply").at(-1);
  eq(pack.op, "packHandoff"); deep(plain(pack.ids), ["s2"]); eq(pack.baseRevision, 5);
  eq(comp.calls.dispatch.length, 1); eq(comp.calls.dispatch[0].text, "打包交底：绝不推main");
  eq(rpcCalls(h, "analyze").length, analyzeBefore, "pack fill must never send");
});

test("Wave3B-6: direct fast answer exits to idle; /grill and /btw intents; bubble strategy-candidate light button writes only on click", async () => {
  const reframe = { summary: "降噪三句：先把邮箱登录做成。", goal: "邮箱登录", terms: [{ raw: "用户体系", formal: "身份认证域" }] };
  let grillState = w3bGrill({ step: "reframe", reframe });
  const hA = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: grillState };
    if (a.endsWith("grill:apply") && p.op === "directFastAnswer") { grillState = w3bGrill({ step: "idle" }); return { ok: true, sessionRevision: 4, grill: grillState }; }
    return defaultRpc(a, p);
  });
  hA.mountComposer(); openBubble(hA); await sleep(60);
  includes(bubble(hA).innerHTML, "降噪三句：先把邮箱登录做成。", "用户体系", "身份认证域", "进入逐题拍板");
  bubbleAction(hA, "grill-direct-fast"); await sleep(80);
  eq(rpcCalls(hA, "grill:apply").at(-1).op, "directFastAnswer");
  eq(w3bCardCount(hA), 0, "direct fast answer returns to idle with no card");
  hA.instance.dispose();

  let srev = 2;
  const h = await mounted((a, p) => {
    if (a.endsWith("analyze")) {
      const btw = p.intent === "btw";
      return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: btw ? "顺带答复正文" : "拍板引导正文", refs: [], decision_kind: "fix_gap", suggested_reply: "请补齐并自测", execution_intent: null, primary_action: { draft_prompt: "请补齐并自测" }, strategy_candidate: btw ? { kind: "preference", text: "偏好周五发布" } : null }, revision: 3, sessionRevision: 3, rounds: 1, grill: p.intent === "grill" ? w3bGrill({ step: "reframe", reframe }) : w3bGrill() };
    }
    if (a.endsWith("strategy:get")) return { ok: true, revision: srev, mode: "stable", items: [], preferences: {}, ephemeral: false };
    if (a.endsWith("strategy:apply") && p.op === "add") { srev++; return { ok: true, revision: srev, mode: "stable", items: [{ id: "m1", kind: p.item.kind, text: p.item.text, source: "manual" }], preferences: {}, ephemeral: false }; }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  setBubbleInput(h, "/grill 帮我拍板登录"); bubbleAction(h, "bubble-ask"); await sleep(80);
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "grill");
  setBubbleInput(h, "/btw 顺带问一句"); bubbleAction(h, "bubble-ask"); await sleep(80);
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "btw");
  includes(bubble(h).innerHTML, "顺带答复正文", "＋ 顺手记入项目战略卡");
  eq(rpcCalls(h, "strategy:apply").length, 0, "candidate must not auto-write before the click");
  bubbleAction(h, "strategy-candidate-add"); await sleep(80);
  const add = rpcCalls(h, "strategy:apply").at(-1);
  eq(add.op, "add"); eq(add.baseRevision, 2); deep(plain(add.item), { kind: "preference", text: "偏好周五发布" });
  includes(bubble(h).innerHTML, "已记入战略卡");
  eq(bubble(h).querySelector('[data-bubble-action="strategy-candidate-add"]'), null);
});

// ---- Wave 3B R2: P1 regressions & interaction defects ----
const w3bAnalyzeRes = (grill, sessionRevision = 9, text = "拍板引导正文") => ({
  ok: true,
  analysis: {
    type: "Final",
    schema_version: 3,
    verdict: "missing_items",
    text,
    refs: [],
    decision_kind: "fix_gap",
    suggested_reply: "请补齐并自测",
    execution_intent: null,
    primary_action: { draft_prompt: "请补齐并自测" },
    strategy_candidate: null,
  },
  revision: 3,
  sessionRevision,
  rounds: 1,
  grill,
});

test("Wave3B R2-1 P1-1: answer/edit/back auto-advance via follow-up grill analyze when question remains", async () => {
  const dec2 = { questionId: "q2", question: W3B_Q.question, choiceId: "o1", label: "邮箱验证码", customText: null };

  // Sub-scenario A: answer keeps step=question with W3B_Q retained -> auto-triggers grill analyze -> review SPEC
  let grillA = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1] });
  const hA = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: grillA };
    if (a.endsWith("grill:apply") && p.op === "answer") {
      grillA = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1, dec2], spec: null, grillRevision: 8 });
      return { ok: true, sessionRevision: 8, grill: grillA };
    }
    if (a.endsWith("analyze") && p.intent === "grill") {
      grillA = w3bGrill({ step: "review", decisions: [W3B_DEC1, dec2], spec: W3B_SPEC, grillRevision: 9 });
      return w3bAnalyzeRes(grillA, 9);
    }
    return defaultRpc(a, p);
  });
  hA.mountComposer(); openBubble(hA); await sleep(60);
  const beforeA = rpcCalls(hA, "analyze").length;
  w3bClick(hA, w3bBtn(hA, "grill-answer", "data-choice-id", "o1"), "R2-1A answer o1");
  await sleep(120);
  eq(rpcCalls(hA, "analyze").length, beforeA + 1, "answer must trigger follow-up grill analyze");
  eq(rpcCalls(hA, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(hA, "analyze").at(-1).intent, "grill");
  includes(bubble(hA).innerHTML, "两周内上线邮箱登录", "拍板开工 → 填入主框");
  hA.instance.dispose();

  // Sub-scenario B: editDecision from review folds back to question and triggers re-confirm grill analyze
  let grillB = w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [W3B_DEC1, dec2], grillRevision: 8 });
  const hB = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), sessionRevision: 8, grill: grillB };
    if (a.endsWith("grill:apply") && p.op === "editDecision") {
      grillB = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 9 });
      return { ok: true, sessionRevision: 9, grill: grillB };
    }
    if (a.endsWith("analyze") && p.intent === "grill") {
      grillB = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 10 });
      return w3bAnalyzeRes(grillB, 10);
    }
    return defaultRpc(a, p);
  });
  hB.mountComposer(); openBubble(hB); await sleep(60);
  const beforeB = rpcCalls(hB, "analyze").length;
  w3bClick(hB, w3bBtn(hB, "grill-edit-decision", "data-question-id", "q2"), "R2-1B edit q2");
  await sleep(120);
  eq(rpcCalls(hB, "analyze").length, beforeB + 1, "editDecision must trigger follow-up grill analyze");
  eq(rpcCalls(hB, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(hB, "analyze").at(-1).intent, "grill");
  includes(rpcCalls(hB, "analyze").at(-1).text, "重新确认");
  includes(bubble(hB).innerHTML, "登录方式选哪种？");
  hB.instance.dispose();

  // Sub-scenario C: back from review returns to question and triggers re-confirm grill analyze
  let grillC = w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [W3B_DEC1, dec2], grillRevision: 8 });
  const hC = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), sessionRevision: 8, grill: grillC };
    if (a.endsWith("grill:apply") && p.op === "back") {
      grillC = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 9 });
      return { ok: true, sessionRevision: 9, grill: grillC };
    }
    if (a.endsWith("analyze") && p.intent === "grill") {
      grillC = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 10 });
      return w3bAnalyzeRes(grillC, 10);
    }
    return defaultRpc(a, p);
  });
  hC.mountComposer(); openBubble(hC); await sleep(60);
  includes(bubble(hC).innerHTML, "两周内上线邮箱登录");
  const beforeC = rpcCalls(hC, "analyze").length;
  bubbleAction(hC, "grill-back");
  await sleep(120);
  eq(rpcCalls(hC, "analyze").length, beforeC + 1, "back must trigger follow-up grill analyze");
  eq(rpcCalls(hC, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(hC, "analyze").at(-1).intent, "grill");
  includes(rpcCalls(hC, "analyze").at(-1).text, "重新确认");
  excludes(bubble(hC).innerHTML, "两周内上线邮箱登录", "拍板开工 → 填入主框");
  includes(bubble(hC).innerHTML, "登录方式选哪种？");
  hC.instance.dispose();
});

test("Wave3B R2-2 P1-5: late grill response from old session never unlocks new session busy lock", async () => {
  const gateA = deferred(), gateB = deferred();
  const dec2 = { questionId: "q2", question: W3B_Q.question, choiceId: "o1", label: "邮箱验证码", customText: null };
  const h = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) return { ok: true, supervising: false };
    if (a.endsWith("thread:state")) {
      const decisions = p.threadId === "t-other" ? [] : [W3B_DEC1];
      return { ...defaultRpc(a, p), grill: w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions }) };
    }
    if (a.endsWith("grill:apply") && p.op === "answer") {
      if (p.threadId === "t-other") {
        return gateB.promise.then(() => ({
          ok: true,
          sessionRevision: 8,
          grill: w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [dec2], spec: null, grillRevision: 8 }),
        }));
      }
      return gateA.promise.then(() => ({
        ok: true,
        sessionRevision: 8,
        grill: w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1, dec2], spec: null, grillRevision: 8 }),
      }));
    }
    if (a.endsWith("analyze") && p.intent === "grill") {
      return w3bAnalyzeRes(w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [dec2], grillRevision: 9 }), 9);
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  const btnA = w3bBtn(h, "grill-answer", "data-choice-id", "o1");
  w3bClick(h, btnA, "A answer o1");
  await sleep(40);
  eq(rpcCalls(h, "grill:apply").length, 1);
  eq(rpcCalls(h, "grill:apply")[0].threadId, "t1");

  w6bMoveSilently(h);
  w3bClick(h, btnA, "stale A answer triggers loadThread");
  await sleep(150);
  eq(rpcCalls(h, "grill:apply").length, 1, "stale DOM click must reload thread without sending grill:apply");
  ensureBubbleOpen(h); await sleep(40);
  const btnB = w3bBtn(h, "grill-answer", "data-choice-id", "o1");
  w3bClick(h, btnB, "B answer o1");
  await sleep(40);
  eq(rpcCalls(h, "grill:apply").length, 2, "B must be able to start while A is still in flight");
  eq(rpcCalls(h, "grill:apply")[1].threadId, "t-other");

  w3bClick(h, btnB, "B duplicate click while in flight");
  w3bClick(h, w3bBtn(h, "grill-answer", "data-choice-id", "o1"), "B DOM click while in flight");
  await sleep(30);
  eq(rpcCalls(h, "grill:apply").length, 2, "B busy lock must block duplicate clicks");

  gateA.resolve(); await sleep(120);
  w3bClick(h, w3bBtn(h, "grill-answer", "data-choice-id", "o1"), "B DOM click after late A");
  w3bClick(h, btnB, "B same-ref click after late A");
  await sleep(40);
  eq(rpcCalls(h, "grill:apply").length, 2, "late A finally must not unlock B busy lock");
  eq(rpcCalls(h, "analyze").length, 0, "late A reply must never trigger grill analyze");

  gateB.resolve(); await sleep(150);
  eq(rpcCalls(h, "analyze").length, 1, "B answer completion triggers analyze once");
  eq(rpcCalls(h, "analyze")[0].threadId, "t-other");
  eq(rpcCalls(h, "analyze")[0].intent, "grill");
  includes(bubble(h).innerHTML, "两周内上线邮箱登录", "拍板开工 → 填入主框");
  h.instance.dispose();
});

test("Wave3B R2-3 P1-3: grill approve backfills strategyCard before sending and refreshes on REVISION_CONFLICT", async () => {
  // Sub-scenario A: initial strategy:get fails at loadThread; approve fetches rev 9 before sending
  let stratGetsA = 0;
  const reviewGrillA = w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [W3B_DEC1] });
  const hA = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: reviewGrillA };
    if (a.endsWith("strategy:get")) {
      stratGetsA++;
      if (stratGetsA === 1) throw Object.assign(new Error("strategy down"), { code: "COMPANION_UNAVAILABLE" });
      return { ok: true, revision: 9, mode: "stable", items: [], preferences: {}, ephemeral: false };
    }
    if (a.endsWith("grill:apply") && p.op === "approve") {
      return {
        ok: true,
        sessionRevision: 9,
        approvedRevision: 10,
        approvedSpecDigest: "digest-abc",
        approvalId: p.approvalId,
        handoffPackage: "#3 包R2A",
        grill: w3bGrill({ step: "package_ready", spec: W3B_SPEC, approvalId: p.approvalId, approvedSpecDigest: "digest-abc", approvedRevision: 10, handoffPackage: "#3 包R2A" }),
        strategyCard: { revision: 10, mode: "stable", items: [{ id: "g1", kind: "spec", text: W3B_SPEC.goal, source: "grill_approved" }], preferences: {}, ephemeral: false },
      };
    }
    return defaultRpc(a, p);
  });
  const compA = hA.mountComposer(); openBubble(hA); await sleep(60);
  bubbleAction(hA, "grill-approve"); await sleep(120);
  const approveA = rpcCalls(hA, "grill:apply").at(-1);
  eq(approveA.op, "approve");
  eq(approveA.projectBaseRevision, 9, "approve must backfill projectBaseRevision from freshly loaded strategyCard");
  eq(compA.calls.dispatch.length, 1);
  eq(compA.calls.dispatch[0].text, "#3 包R2A");
  hA.instance.dispose();

  // Sub-scenario B: approve hits REVISION_CONFLICT -> refreshes strategy & thread, toasts, and succeeds on retry with rev 10
  let stratRevB = 2, approveCountB = 0;
  const reviewGrillB = w3bGrill({ step: "review", spec: W3B_SPEC, decisions: [W3B_DEC1] });
  const hB = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: reviewGrillB };
    if (a.endsWith("strategy:get")) return { ok: true, revision: stratRevB, mode: "stable", items: [], preferences: {}, ephemeral: false };
    if (a.endsWith("grill:apply") && p.op === "approve") {
      approveCountB++;
      if (approveCountB === 1) return { ok: false, code: "REVISION_CONFLICT" };
      return {
        ok: true,
        sessionRevision: 9,
        approvedRevision: 11,
        approvedSpecDigest: "digest-abc",
        approvalId: p.approvalId,
        handoffPackage: "#3 包R2B",
        grill: w3bGrill({ step: "package_ready", spec: W3B_SPEC, approvalId: p.approvalId, approvedSpecDigest: "digest-abc", approvedRevision: 11, handoffPackage: "#3 包R2B" }),
        strategyCard: { revision: 11, mode: "stable", items: [], preferences: {}, ephemeral: false },
      };
    }
    return defaultRpc(a, p);
  });
  const compB = hB.mountComposer(); openBubble(hB); await sleep(60);
  stratRevB = 10;
  const getsBeforeConflict = rpcCalls(hB, "strategy:get").length;
  bubbleAction(hB, "grill-approve"); await sleep(150);
  ok(rpcCalls(hB, "strategy:get").length > getsBeforeConflict, "REVISION_CONFLICT must refresh strategy:get");
  ok(hB.toasts.some(t => t.includes("已刷新")), "conflict toast must confirm refresh");
  eq(compB.calls.dispatch.length, 0);

  bubbleAction(hB, "grill-approve"); await sleep(120);
  const approvesB = rpcCalls(hB, "grill:apply").filter(p => p.op === "approve");
  eq(approvesB.length, 2);
  eq(approvesB[1].projectBaseRevision, 10, "second approve must carry refreshed projectBaseRevision=10");
  eq(compB.calls.dispatch.length, 1);
  eq(compB.calls.dispatch[0].text, "#3 包R2B");
  hB.instance.dispose();
});

test("Wave3B R2-4 P1-4: single-slot approvalId reuses on timeout retry and mints fresh IDs across A->B->A", async () => {
  const specA = { ...W3B_SPEC, digest: "digest-A" };
  const specB = { ...W3B_SPEC, digest: "digest-B" };
  let sessionRev = 3, analyzeTurn = 0;
  let grillState = w3bGrill({ step: "review", spec: specA, decisions: [W3B_DEC1] });
  const ids = [];
  const h = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), sessionRevision: sessionRev, grill: grillState };
    if (a.endsWith("grill:apply")) {
      if (p.op === "approve") {
        ids.push(p.approvalId);
        const e = new Error("timeout");
        e.code = "DEADLINE_EXCEEDED";
        throw e;
      }
      if (p.op === "back") {
        grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: ++sessionRev });
        return { ok: true, sessionRevision: sessionRev, grill: grillState };
      }
    }
    if (a.endsWith("analyze") && p.intent === "grill") {
      analyzeTurn++;
      const nextSpec = analyzeTurn === 1 ? specB : specA;
      grillState = w3bGrill({ step: "review", spec: nextSpec, decisions: [W3B_DEC1], grillRevision: ++sessionRev });
      return w3bAnalyzeRes(grillState, sessionRev);
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);

  bubbleAction(h, "grill-approve"); await sleep(120);
  const A1 = ids[0];
  ok(A1, "first approve records A1");

  bubbleAction(h, "grill-approve"); await sleep(120);
  const A1Retry = ids[1];
  eq(A1Retry, A1, "timeout retry on specA must reuse A1");

  bubbleAction(h, "grill-back"); await sleep(150);
  includes(bubble(h).innerHTML, "两周内上线邮箱登录", "拍板开工 → 填入主框");

  bubbleAction(h, "grill-approve"); await sleep(120);
  const B1 = ids[2];
  ok(B1 && B1 !== A1, "specB approve must mint B1 !== A1");

  bubbleAction(h, "grill-back"); await sleep(150);
  includes(bubble(h).innerHTML, "两周内上线邮箱登录", "拍板开工 → 填入主框");

  bubbleAction(h, "grill-approve"); await sleep(120);
  const A2 = ids[3];
  eq(ids.length, 4);
  eq(A1Retry, A1);
  assert.notEqual(B1, A1);
  assert.notEqual(A2, A1, "returning A->B->A must mint fresh A2 instead of reusing A1");
  assert.notEqual(A2, B1);
  h.instance.dispose();
});

test("Wave3B R2-5 P1-2: muting steward observation routes to ledger:forget and never touches config:set", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:forget")) return { ok: true, revision: 10, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  includes(bubble(h).innerHTML, "导出按钮还没测通");
  const muteBtn = w3bBtn(h, "memory-mute-observation");
  ok(muteBtn, "observation mute button must exist");
  const obs = muteBtn.getAttribute("data-observation-text");
  ok(obs, "data-observation-text must be populated");

  w3bClick(h, muteBtn, "mute observation");
  await sleep(100);
  eq(rpcCalls(h, "ledger:forget").length, 1);
  eq(rpcCalls(h, "ledger:forget")[0].term, obs);
  eq(rpcCalls(h, "config:set").length, 0, "muting observation must never touch global redaction config:set");
  ok(h.toasts.some(t => t.includes("已静默")), "toast must confirm observation muted");
  eq(w3bBtn(h, "memory-mute-observation", "data-observation-text", obs), null, "muted observation must be hidden immediately");
  h.instance.dispose();
});

test("Wave3B R2-6 item-8: remote memory book is read-only and hides all edit/delete/add/pack/mute controls", async () => {
  const items = [{ id: "s1", kind: "redline", text: "绝不推main", source: "manual" }];
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, revision: 2, mode: "stable", items, preferences: {}, ephemeral: false };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  ok(w3bBtn(h, "memory-edit-rule"), "local steward renders memory-edit-rule");

  h.hooks.readRemoteProjection = () => fakeRemotePayload();
  switchContext(h, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" });
  await sleep(100);
  ensureBubbleOpen(h); await sleep(40);
  bubbleAction(h, "view-steward"); await sleep(60);

  includes(bubble(h).innerHTML, "绝不推main");
  eq(w3bBtn(h, "memory-edit-rule"), null, "remote hides memory-edit-rule");
  eq(w3bBtn(h, "steward-dismiss-rule"), null, "remote hides steward-dismiss-rule");
  eq(bubble(h).querySelector('[data-steward-rule-input="true"]'), null, "remote hides steward-add-rule input");
  eq(w3bBtn(h, "steward-add-rule"), null, "remote hides steward-add-rule button");
  eq(w3bBtn(h, "memory-pack-selected"), null, "remote hides memory-pack-selected");
  eq(w3bBtn(h, "memory-mute-observation"), null, "remote hides memory-mute-observation");
  eq(rpcCalls(h, "strategy:apply").length, 0);
  h.instance.dispose();
});

test("Wave3B R2-7 item-9: rule edit REVISION_CONFLICT preserves user draft in input and succeeds on second save", async () => {
  let rev = 2;
  let items = [{ id: "s2", kind: "redline", text: "绝不推main", source: "manual" }];
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, revision: rev, mode: "stable", items, preferences: {}, ephemeral: false };
    if (a.endsWith("strategy:apply") && p.op === "update") {
      if (p.baseRevision !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      items = items.map(i => i.id === p.item.id ? { ...i, text: p.item.text } : i);
      rev++;
      return { ok: true, revision: rev, mode: "stable", items, preferences: {}, ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);

  w3bClick(h, w3bBtn(h, "memory-edit-rule", "data-rule-id", "s2"), "edit s2");
  await sleep(40);
  const editInp = bubble(h).querySelector('[data-memory-edit-input="true"]');
  ok(editInp, "edit input rendered");
  editInp.value = "绝不推main含预览环境";
  bubble(h).dispatch("input", { target: editInp });

  // Simulate concurrent external write bumping server revision & text
  rev = 3;
  items = [{ id: "s2", kind: "redline", text: "服务端已改文本", source: "manual" }];

  w3bClick(h, w3bBtn(h, "memory-save-rule"), "first save hits conflict");
  await sleep(150);
  const preservedInp = bubble(h).querySelector('[data-memory-edit-input="true"]');
  ok(preservedInp, "edit input remains open after conflict");
  eq(preservedInp.value, "绝不推main含预览环境", "draft must stay preserved instead of overwritten by server text");
  ok(h.toasts.some(t => t.includes("草稿已保留")), "toast confirms draft preservation");

  w3bClick(h, w3bBtn(h, "memory-save-rule"), "second save succeeds with refreshed rev");
  await sleep(120);
  const updates = rpcCalls(h, "strategy:apply").filter(p => p.op === "update");
  eq(updates.length, 2);
  eq(updates[1].baseRevision, 3);
  eq(updates[1].item.text, "绝不推main含预览环境");
  eq(bubble(h).querySelector('[data-memory-edit-input="true"]'), null, "edit input closes after successful save");
  h.instance.dispose();
});

test("Wave3B R2-8 item-10: memory-pack-selected renders copy status and draft preview directly inside memory book view", async () => {
  const items = [{ id: "s2", kind: "redline", text: "绝不推main", source: "manual" }];
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, revision: 2, mode: "stable", items, preferences: {}, ephemeral: false };
    if (a.endsWith("strategy:apply") && p.op === "packHandoff") return { ok: true, revision: 2, handoffPackage: "打包交底：绝不推main" };
    return defaultRpc(a, p);
  });
  const comp = h.mountComposer({ editorOpts: { text: "用户原稿".repeat(50) } });
  openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);

  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "s2"), "check s2");
  await sleep(40);
  bubbleAction(h, "memory-pack-selected");
  await sleep(100);

  eq(comp.calls.dispatch.length, 0, "non-empty main composer must stay untouched");
  ok(h.copied.some(t => t.includes("打包交底：绝不推main")), "handoff package copied to clipboard");
  const html = bubble(h).innerHTML;
  includes(html, "data-mem-layer", "已复制到剪贴板", "打包交底：绝不推main");
  h.instance.dispose();
});

test("Wave3B R2-9 P1-6: V3 protocol gate blocks grill:apply and strategy:apply when protocolVersion downgrades to 2", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("status") && a.includes("companion:status")) return { ...defaultRpc(a, p), protocolVersion: 2 };
    if (a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), protocolVersion: 2, grill: w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1] }) };
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "登录方式选哪种？");

  w3bClick(h, w3bBtn(h, "grill-answer", "data-choice-id", "o1"), "answer o1 under protocol v2");
  await sleep(80);
  eq(rpcCalls(h, "grill:apply").length, 0, "downgraded protocolVersion=2 must refuse grill:apply");

  bubbleAction(h, "view-steward"); await sleep(60);
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]');
  ok(inp, "local steward add-rule input exists");
  inp.value = "降级也别写";
  bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule");
  await sleep(80);
  eq(rpcCalls(h, "strategy:apply").length, 0, "downgraded protocolVersion=2 must refuse strategy:apply");
  h.instance.dispose();
});

test("Wave3B R2-10 item-7: setMode refreshes strategy on REVISION_CONFLICT and suppresses late cross-session conflict banner", async () => {
  const itemsA = [{ id: "a1", kind: "redline", text: "A项目红线", source: "manual" }];
  const itemsB = [{ id: "b1", kind: "redline", text: "B项目红线", source: "manual" }];

  // Part 1: same-session conflict triggers loadStrategy refresh so next toggle uses rev 5
  let revA = 2, modeA = "stable";
  const h1 = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) {
      return p.threadId === "t-other"
        ? { ok: true, revision: 7, mode: "stable", items: itemsB, preferences: {}, ephemeral: false }
        : { ok: true, revision: revA, mode: modeA, items: itemsA, preferences: {}, ephemeral: false };
    }
    if (a.endsWith("strategy:apply") && p.op === "setMode") {
      if (p.baseRevision !== revA) return { ok: false, code: "REVISION_CONFLICT" };
      revA++;
      modeA = p.mode;
      return { ok: true, revision: revA, mode: modeA, items: itemsA, preferences: {}, ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  h1.mountComposer(); openBubble(h1); await sleep(60);
  revA = 5;
  const getsBefore = rpcCalls(h1, "strategy:get").length;
  syntheticAction(h1, "strategy-mode-toggle"); await sleep(120);
  ok(rpcCalls(h1, "strategy:get").length > getsBefore, "conflict on setMode must refresh strategy:get");

  syntheticAction(h1, "strategy-mode-toggle"); await sleep(120);
  const lastModeA = rpcCalls(h1, "strategy:apply").at(-1);
  eq(lastModeA.op, "setMode");
  eq(lastModeA.baseRevision, 5, "retried setMode must send refreshed baseRevision=5");
  h1.instance.dispose();

  // Part 2: cross-session late REVISION_CONFLICT from A never renders error into B or pollutes B's rev 7
  const gate = deferred();
  let setModeCalls = 0, revB = 7, modeB = "stable";
  const h2 = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) {
      return p.threadId === "t-other"
        ? { ok: true, revision: revB, mode: modeB, items: itemsB, preferences: {}, ephemeral: false }
        : { ok: true, revision: 2, mode: "stable", items: itemsA, preferences: {}, ephemeral: false };
    }
    if (a.endsWith("strategy:apply") && p.op === "setMode") {
      setModeCalls++;
      if (setModeCalls === 1) return gate.promise;
      if (p.baseRevision !== revB) return { ok: false, code: "REVISION_CONFLICT" };
      revB++;
      modeB = p.mode;
      return { ok: true, revision: revB, mode: modeB, items: itemsB, preferences: {}, ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  h2.mountComposer(); openBubble(h2); await sleep(60);
  syntheticAction(h2, "strategy-mode-toggle"); await sleep(40);
  local(h2, "t-other"); await sleep(120);
  openBubble(h2); await sleep(40);
  gate.resolve({ ok: false, code: "REVISION_CONFLICT" });
  await sleep(150);

  excludes(bubble(h2).innerHTML, "草稿还留着");
  syntheticAction(h2, "strategy-mode-toggle"); await sleep(120);
  const bMode = rpcCalls(h2, "strategy:apply").at(-1);
  eq(bMode.threadId, "t-other");
  eq(bMode.op, "setMode");
  eq(bMode.baseRevision, 7, "session B must keep its own baseRevision=7 untouched by late A conflict");
  h2.instance.dispose();
});

test("Wave3B R3 P1-1: late ledger:forget response from old session never unlocks new session busy lock", async () => {
  const gateA = deferred(), gateB = deferred();
  const h = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) return { ok: true, supervising: false };
    if (a.endsWith("ledger:forget")) {
      return (p.threadId === "t-other" ? gateB : gateA).promise.then(() => ({
        ok: true,
        revision: p.threadId === "t-other" ? 11 : 10,
        brief: BRIEF,
        markdown: BRIEF_MARKDOWN,
      }));
    }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  const btnA = w3bBtn(h, "memory-mute-observation");
  ok(btnA, "session A observation mute button must exist");
  const obs = btnA.getAttribute("data-observation-text");
  ok(obs, "data-observation-text must be populated");

  w3bClick(h, btnA, "A mute observation");
  await sleep(40);
  deep(rpcCalls(h, "ledger:forget").map(p => p.threadId), ["t1"]);

  w6bMoveSilently(h);
  w3bClick(h, btnA, "stale A mute triggers loadThread");
  await sleep(150);
  deep(rpcCalls(h, "ledger:forget").map(p => p.threadId), ["t1"], "stale A click must reload B without sending ledger:forget");

  ensureBubbleOpen(h); await sleep(40);
  bubbleAction(h, "view-steward"); await sleep(60);
  const btnB = w3bBtn(h, "memory-mute-observation", "data-observation-text", obs);
  ok(btnB, "session B observation mute button must exist");
  w3bClick(h, btnB, "B mute observation");
  await sleep(40);
  deep(rpcCalls(h, "ledger:forget").map(p => p.threadId), ["t1", "t-other"]);

  w3bClick(h, btnB, "B duplicate click while in flight");
  await sleep(30);
  deep(rpcCalls(h, "ledger:forget").map(p => p.threadId), ["t1", "t-other"]);

  gateA.resolve(); await sleep(120);
  eq(h.toasts.some(t => t.includes("已静默")), false, "late A response must not toast in session B");
  w3bClick(h, w3bBtn(h, "memory-mute-observation", "data-observation-text", obs), "B DOM click after late A");
  w3bClick(h, btnB, "B same-ref click after late A");
  await sleep(40);
  deep(rpcCalls(h, "ledger:forget").map(p => p.threadId), ["t1", "t-other"], "late A finally must not unlock B busy lock");

  gateB.resolve(); await sleep(120);
  deep(rpcCalls(h, "ledger:forget").map(p => p.threadId), ["t1", "t-other"]);
  ok(h.toasts.some(t => t.includes("已静默")), "session B completion must toast once");
  eq(w3bBtn(h, "memory-mute-observation", "data-observation-text", obs), null, "session B muted observation must be hidden");
  h.instance.dispose();
});

test("Wave3B R3 P1-2: late memory-save-rule (strategy:apply update) from old session never unlocks new session busy lock", async () => {
  const gateA = deferred(), gateB = deferred();
  let itemsA = [{ id: "s1", kind: "redline", text: "A项目红线", source: "manual" }];
  let itemsB = [{ id: "s2", kind: "redline", text: "B项目红线", source: "manual" }];
  const h = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) return { ok: true, supervising: false };
    if (a.endsWith("strategy:get")) {
      return p.threadId === "t-other"
        ? { ok: true, revision: 5, mode: "stable", items: itemsB, preferences: {}, ephemeral: false }
        : { ok: true, revision: 2, mode: "stable", items: itemsA, preferences: {}, ephemeral: false };
    }
    if (a.endsWith("strategy:apply") && p.op === "update") {
      if (p.threadId === "t-other") {
        return gateB.promise.then(() => {
          itemsB = itemsB.map(i => i.id === p.item.id ? { ...i, text: p.item.text } : i);
          return { ok: true, revision: 6, mode: "stable", items: itemsB, preferences: {}, ephemeral: false };
        });
      }
      return gateA.promise.then(() => {
        itemsA = itemsA.map(i => i.id === p.item.id ? { ...i, text: p.item.text } : i);
        return { ok: true, revision: 3, mode: "stable", items: itemsA, preferences: {}, ephemeral: false };
      });
    }
    return defaultRpc(a, p);
  });
  const updates = () => rpcCalls(h, "strategy:apply").filter(p => p.op === "update");
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  w3bClick(h, w3bBtn(h, "memory-edit-rule", "data-rule-id", "s1"), "edit s1 in A");
  await sleep(40);
  const inpA = bubble(h).querySelector('[data-memory-edit-input="true"]');
  ok(inpA, "session A edit input rendered");
  inpA.value = "A项目红线更新";
  bubble(h).dispatch("input", { target: inpA });
  const btnA = w3bBtn(h, "memory-save-rule");
  w3bClick(h, btnA, "save s1 in A");
  await sleep(40);
  deep(updates().map(p => p.threadId), ["t1"]);

  w6bMoveSilently(h);
  w3bClick(h, btnA, "stale A save triggers loadThread");
  await sleep(150);
  deep(updates().map(p => p.threadId), ["t1"], "stale A save must reload B without sending update");

  ensureBubbleOpen(h); await sleep(40);
  bubbleAction(h, "view-steward"); await sleep(60);
  w3bClick(h, w3bBtn(h, "memory-edit-rule", "data-rule-id", "s2"), "edit s2 in B");
  await sleep(40);
  const inpB = bubble(h).querySelector('[data-memory-edit-input="true"]');
  ok(inpB, "session B edit input rendered");
  inpB.value = "B项目红线更新";
  bubble(h).dispatch("input", { target: inpB });
  const btnB = w3bBtn(h, "memory-save-rule");
  w3bClick(h, btnB, "save s2 in B");
  await sleep(40);
  deep(updates().map(p => p.threadId), ["t1", "t-other"]);

  w3bClick(h, btnB, "B duplicate save while in flight");
  await sleep(30);
  deep(updates().map(p => p.threadId), ["t1", "t-other"]);

  gateA.resolve(); await sleep(120);
  ok(bubble(h).querySelector('[data-memory-edit-input="true"]'), "late A update must not close session B edit input");
  w3bClick(h, w3bBtn(h, "memory-save-rule"), "B DOM save after late A");
  w3bClick(h, btnB, "B same-ref save after late A");
  await sleep(40);
  deep(updates().map(p => p.threadId), ["t1", "t-other"], "late A finally must not unlock B save busy lock");

  gateB.resolve(); await sleep(120);
  deep(updates().map(p => p.threadId), ["t1", "t-other"]);
  eq(bubble(h).querySelector('[data-memory-edit-input="true"]'), null, "session B edit input closes after B completes");
  includes(bubble(h).innerHTML, "B项目红线更新");
  h.instance.dispose();
});

test("Wave3B R3 P1-3: late memory-pack-selected (strategy:apply packHandoff) from old session never unlocks new session busy lock", async () => {
  const gateA = deferred(), gateB = deferred();
  const itemsA = [{ id: "s1", kind: "redline", text: "A项目红线", source: "manual" }];
  const itemsB = [{ id: "s2", kind: "redline", text: "B项目红线", source: "manual" }];
  const h = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) return { ok: true, supervising: false };
    if (a.endsWith("strategy:get")) {
      return p.threadId === "t-other"
        ? { ok: true, revision: 5, mode: "stable", items: itemsB, preferences: {}, ephemeral: false }
        : { ok: true, revision: 2, mode: "stable", items: itemsA, preferences: {}, ephemeral: false };
    }
    if (a.endsWith("strategy:apply") && p.op === "packHandoff") {
      return p.threadId === "t-other"
        ? gateB.promise.then(() => ({ ok: true, revision: 5, handoffPackage: "交底包B：B项目红线" }))
        : gateA.promise.then(() => ({ ok: true, revision: 2, handoffPackage: "交底包A：A项目红线" }));
    }
    return defaultRpc(a, p);
  });
  const packs = () => rpcCalls(h, "strategy:apply").filter(p => p.op === "packHandoff");
  const comp = h.mountComposer();
  openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "s1"), "check s1 in A");
  await sleep(40);
  const btnA = w3bBtn(h, "memory-pack-selected");
  w3bClick(h, btnA, "pack s1 in A");
  await sleep(40);
  deep(packs().map(p => p.threadId), ["t1"]);

  w6bMoveSilently(h);
  w3bClick(h, btnA, "stale A pack triggers loadThread");
  await sleep(150);
  deep(packs().map(p => p.threadId), ["t1"], "stale A pack must reload B without sending packHandoff");

  ensureBubbleOpen(h); await sleep(40);
  bubbleAction(h, "view-steward"); await sleep(60);
  w3bClick(h, w3bBtn(h, "memory-pack-toggle", "data-rule-id", "s2"), "check s2 in B");
  await sleep(40);
  const btnB = w3bBtn(h, "memory-pack-selected");
  w3bClick(h, btnB, "pack s2 in B");
  await sleep(40);
  deep(packs().map(p => p.threadId), ["t1", "t-other"]);

  w3bClick(h, btnB, "B duplicate pack while in flight");
  await sleep(30);
  deep(packs().map(p => p.threadId), ["t1", "t-other"]);

  gateA.resolve(); await sleep(120);
  eq(comp.calls.dispatch.length, 0, "late A packHandoff must never fill composer in session B");
  w3bClick(h, w3bBtn(h, "memory-pack-selected"), "B DOM pack after late A");
  w3bClick(h, btnB, "B same-ref pack after late A");
  await sleep(40);
  deep(packs().map(p => p.threadId), ["t1", "t-other"], "late A finally must not unlock B pack busy lock");

  gateB.resolve(); await sleep(120);
  deep(packs().map(p => p.threadId), ["t1", "t-other"]);
  eq(comp.calls.dispatch.length, 1, "session B packHandoff fills composer once");
  eq(comp.calls.dispatch[0].text, "交底包B：B项目红线");
  h.instance.dispose();
});

// ---- Wave 4B: armory menu, CEO settings, supervision consumption, L2 draft lock, ghost Tiptap regain ----
test("Wave4B-1 armory: slash menu filters, Esc closes menu only, pick/direct send armory intents as manual ask (never L2)", async () => {
  let srev = 3;
  const final = { type: "Final", schema_version: 3, verdict: "missing_items", text: "大招答复正文", refs: [], decision_kind: "fix_gap", suggested_reply: "请按这个大招继续", execution_intent: null, primary_action: { draft_prompt: "请按这个大招继续" } };
  const h = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: final, revision: 3, sessionRevision: ++srev, rounds: 0, executionDraft: null, supervision: null }
    : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep(60);
  eq(bubble(h).querySelector('[data-armory-menu="true"]'), null, "armory menu starts closed");
  bubbleAction(h, "open-armory"); await sleep(40);
  const menuBtns = () => bubble(h).querySelectorAll("[data-armory-command]");
  eq(menuBtns().length, 3, "slash button opens 3 core weapons (/grill, /scout, /redteam)");
  for (const [cmd, intent] of [["/grill", "grill"], ["/scout", "scout"], ["/redteam", "armory:redteam"]]) {
    const el = bubble(h).querySelector(`[data-armory-command="${cmd}"]`);
    ok(el, "missing core weapon " + cmd);
    eq(el.getAttribute("data-armory-intent"), intent, cmd + " intent");
    ok(bubble(h).innerHTML.includes(">" + cmd + " "), cmd + " label");
  }
  const elRed = setBubbleInput(h, "/red"); await sleep(40);
  eq(menuBtns().length, 1, "/red filters to exactly one command");
  ok(bubble(h).querySelector('[data-armory-command="/redteam"]'), "/redteam survives filter");
  eq(bubble(h).querySelector('[data-armory-command="/grill"]'), null, "/grill filtered out");
  // Esc closes only the menu, bubble + input stay alive.
  ok(menuBtns().length > 0, "menu buttons present before Esc close");
  bubble(h).dispatch("keydown", { target: elRed, key: "Escape", isComposing: false, preventDefault() {} });
  await sleep(40);
  eq(bubble(h).querySelector('[data-armory-menu="true"]'), null, "Esc closes armory menu first");
  eq(menuBtns().length, 0, "Esc removes every armory menu button");
  ok(bubbleInput(h), "bubble input survives Esc-close-menu");
  ok(bubble(h).innerHTML.includes("t3-comp-bubble"), "bubble itself stays open after Esc-close-menu");
  // Typing a slash prefix reopens filtered; picking /grill sends manual ask with grill intent.
  setBubbleInput(h, "/gr"); await sleep(40);
  ok(bubble(h).querySelector('[data-armory-command="/grill"]'), "/gr reopens menu filtered to /grill");
  const beforeAnalyze = rpcCalls(h, "analyze").length;
  w3bClick(h, bubble(h).querySelector('[data-armory-command="/grill"]'), "pick /grill");
  await sleep(100);
  eq(rpcCalls(h, "analyze").length, beforeAnalyze + 1, "pick sends exactly one analyze");
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "grill");
  ok(String(rpcCalls(h, "analyze").at(-1).text).startsWith("/grill"), "pick text carries /grill");
  // Direct typed commands parse to armory intents, still manual ask.
  setBubbleInput(h, "/100x 帮我看看这个接口慢在哪"); bubbleAction(h, "bubble-ask"); await sleep(100);
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "armory:100x");
  setBubbleInput(h, "/first 为什么要这样设计"); bubbleAction(h, "bubble-ask"); await sleep(100);
  eq(rpcCalls(h, "analyze").at(-1).intent, "armory:first");
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0, "armory intents never enter L2");
  h.instance.dispose();
});

test("Wave4B-2 CEO settings: 4 blocks, folded tech diag, retired radar gone, preferences/mode/export wire", async () => {
  let rev = 2, mode = "stable";
  let prefs = {};
  const items = [{ id: "s1", kind: "redline", text: "绝不推main", source: "manual" }];
  const h = await mounted((a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, revision: rev, mode, items, preferences: prefs, ephemeral: false };
    if (a.endsWith("strategy:apply")) {
      if (p.op === "packHandoff") return p.baseRevision === rev ? { ok: true, revision: rev, handoffPackage: "脱敏战略卡：绝不推main" } : { ok: false, code: "REVISION_CONFLICT" };
      if (p.baseRevision !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "setPreferences") prefs = p.preferences;
      if (p.op === "setMode") mode = p.mode;
      rev++;
      return { ok: true, revision: rev, mode, items, preferences: prefs, ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  await sleep(60);
  const el = pane(h, true);
  const html = el.innerHTML;
  for (const n of [1, 2, 3, 4]) ok(html.includes(`data-ceo-block="${n}"`), "CEO block " + n + " rendered");
  ok(html.indexOf('data-ceo-block="1"') < html.indexOf('data-ceo-block="2"') && html.indexOf('data-ceo-block="2"') < html.indexOf('data-ceo-block="3"') && html.indexOf('data-ceo-block="3"') < html.indexOf('data-ceo-block="4"'), "CEO blocks in order");
  includes(html, 'name="companionSensitivity"', 'name="companionTabLength"', 'name="companionL2Experimental"', 'name="companionMaxRounds"',
    "🔒 小人独立记忆 · 主会话默认 0 可见", 'data-action="companion-export-strategy"',
    '<details class="t3-comp-tech-diag">', "技术诊断与高级脱敏",
    "底部切模型仅作用于当前会话", "10 轮", "架构大改", "永不自动托管");
  for (const kind of ["redline_conflict", "scope_bloat", "missing_verification", "repeat_mistake", "root_cause_bypass", "jargon_or_vague", "active_explore"]) {
    ok(html.includes(`name="companionSymptom-${kind}"`), "symptom switch " + kind);
  }
  ok(!/<details class="t3-comp-tech-diag"[^>]*\bopen\b/.test(html), "tech diag starts folded");
  const diagAt = html.indexOf('<details class="t3-comp-tech-diag">');
  ok(diagAt > html.indexOf('data-ceo-block="4"'), "tech diag lives inside block 4");
  for (const name of ["companionTimeout", "companionBlockApiKeyFallback", "companionEnforceContributorOff", "companionRedSecrets", "companionRedPersonal", "companionCustomWords", "companionAllowWords", "companionBlockKinds", "companionRulePrefix", "companionRuleAction", "companionRedTestText"]) {
    ok(html.indexOf(`name="${name}"`) > diagAt, name + " folded inside tech diag");
  }
  ok(html.indexOf('data-action="companion-probe"') > diagAt, "probe folded inside tech diag");
  ok(html.indexOf("data-companion-route") > diagAt, "route folded inside tech diag");
  excludes(html, 'name="companionAdvisorAuto"', 'name="companionAdvisorCooldown"', 'name="companionAdvisorMaxAuto"', 'name="companionAdvisorDirty"',
    'name="companionAdvisorHygiene"', 'name="companionAdvisorStalled"', 'name="companionAdvisorProjectTurns"', 'name="companionAdvisorProjectSessions"');
  // Sensitivity -> setPreferences with CAS + full narrowed defaults merged.
  change(h, "Sensitivity", "high"); await sleep(100);
  let call = rpcCalls(h, "strategy:apply").at(-1);
  eq(call.op, "setPreferences"); eq(call.baseRevision, 2); eq(call.preferences.sensitivity, "high"); eq(call.preferences.tabLength, "medium");
  deep(Object.keys(plain(call.preferences.enabledSymptoms)).sort(), ["active_explore", "jargon_or_vague", "missing_verification", "redline_conflict", "repeat_mistake", "root_cause_bypass", "scope_bloat"]);
  ok(Object.values(plain(call.preferences.enabledSymptoms)).every(v => v === true), "all 7 symptoms default enabled");
  // One symptom switch off keeps the rest + earlier sensitivity.
  change(h, "Symptom-scope_bloat", "", false); await sleep(100);
  call = rpcCalls(h, "strategy:apply").at(-1);
  eq(call.op, "setPreferences"); eq(call.preferences.sensitivity, "high");
  eq(call.preferences.enabledSymptoms.scope_bloat, false); eq(call.preferences.enabledSymptoms.redline_conflict, true);
  // Tab length preference.
  change(h, "TabLength", "long"); await sleep(100);
  call = rpcCalls(h, "strategy:apply").at(-1);
  eq(call.op, "setPreferences"); eq(call.preferences.tabLength, "long");
  // Project mode via setMode CAS.
  const modeTarget = { getAttribute: (n) => n === "data-mode" ? "active" : null, dataset: { mode: "active" } };
  h.actions.click["companion-set-mode"](modeTarget, undefined, {}); await sleep(100);
  call = rpcCalls(h, "strategy:apply").at(-1);
  eq(call.op, "setMode"); eq(call.mode, "active");
  // Export redacted strategy card copies server package.
  h.copied.length = 0;
  click(h, "export-strategy"); await sleep(150);
  ok(rpcCalls(h, "strategy:apply").some(p => p.op === "packHandoff"), "export calls packHandoff");
  ok(h.copied.some(t => t.includes("脱敏战略卡")), "export copies redacted package to clipboard");
  h.instance.dispose();
});

test("Wave4B-2b CEO settings: remote project mode is read-only with a plain hint", async () => {
  const h = createHarness({ context: { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" } });
  h.hooks.readRemoteProjection = () => fakeRemotePayload();
  h.instance = await mountPlugin(h); await sleep(100);
  const html = pane(h, true).innerHTML;
  includes(html, "远端会话只读");
  ok(/companion-set-mode[^>]*disabled/.test(html), "remote mode buttons disabled");
  h.instance.dispose();
});

test("Wave4B-3 observations+nudge: backend observations fill layer 3 zero-dot; nudge needs a manual click (never L2)", async () => {
  let srev = 3;
  const supervision = {
    mode: "stable",
    symptom: { kind: "repeat_mistake", priority: 4, reason: "复犯", fingerprint: "fp", hitCount: 3, repeatEscalation: true, recommendedArmory: "armory:immune", evidenceIds: ["m1"] },
    armoryNudge: { intent: "armory:immune", label: "#8 同类 Bug 永久免疫", reason: "同类问题复犯", milestoneKey: "repeat:fp" },
    softHint: "慢一点", droppedCount: 0,
  };
  const observations = [
    { kind: "repeat_mistake", fingerprint: "fp-repeat", hitCount: 3, firstSequence: 1, lastSequence: 9, evidenceIds: ["m1"], shownAtMs: 1, suppressedUntilMs: 0, status: "active" },
    { kind: "scope_bloat", fingerprint: "fp-bloat", hitCount: 1, firstSequence: 2, lastSequence: 8, evidenceIds: [], shownAtMs: 0, suppressedUntilMs: 0, status: "active" },
  ];
  const h = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), observations };
    if (a.endsWith(":analyze")) return {
      ok: true,
      analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "复犯答复正文", refs: [], decision_kind: "fix_gap", suggested_reply: "先按 #8 设计防复发", execution_intent: null, primary_action: { draft_prompt: "先按 #8 设计防复发" } },
      revision: 3, sessionRevision: ++srev, rounds: 0, executionDraft: null, supervision,
    };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(60);
  bubbleAction(h, "view-steward"); await sleep(60);
  const book = bubble(h).innerHTML;
  includes(book, "repeat_mistake · 命中 3 次", "scope_bloat · 命中 1 次");
  ok(!book.includes("第 3 层 · 监工观察（"), "layer 3 stays zero-dot with backend observations");
  bubbleAction(h, "view-chat"); await sleep(40);
  setBubbleInput(h, "为什么总复犯？"); bubbleAction(h, "bubble-ask"); await sleep(120);
  const nudgeBtn = bubble(h).querySelector('[data-bubble-action="armory-nudge"]');
  ok(nudgeBtn, "armory nudge bar rendered as one clickable line");
  includes(bubble(h).innerHTML, "#8 同类 Bug 永久免疫");
  eq(nudgeBtn.getAttribute("data-armory-intent"), "armory:immune");
  const analyzeBefore = rpcCalls(h, "analyze").length;
  eq(rpcCalls(h, "analyze").filter(p => p.intent === "armory:immune").length, 0, "nudge must not auto-fire");
  w3bClick(h, nudgeBtn, "click armory nudge");
  await sleep(120);
  eq(rpcCalls(h, "analyze").length, analyzeBefore + 1, "nudge click sends exactly one analyze");
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  eq(rpcCalls(h, "analyze").at(-1).intent, "armory:immune");
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0, "nudge never enters L2");
  h.instance.dispose();
});

function wave4bL2Harness({ maxRounds, executionDraft }) {
  return (async () => {
    let seq = 10, roundsNow = 0, srev = 7;
    const h = createHarness({ rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds } } };
      if (a.endsWith("thread:state")) { await sleep(5); return { protocolVersion: 3, authGeneration: 4, sessionRevision: srev, generation: 0, pendingL2: null, supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: roundsNow, muted: false, lastMessageAtMs: Date.now() }; }
      if (a.endsWith(":analyze") && p.automatic) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "托管正文", refs: [], decision_kind: "fix_gap", suggested_reply: null, execution_intent: "fill_missing_result", primary_action: null }, executionDraft, supervision: null, revision: 3, sessionRevision: ++srev, rounds: roundsNow };
      if (a.endsWith("session:apply")) {
        const confirmed = p.op === "reportL2Attempt" && p.state === "confirmed";
        if (confirmed) roundsNow = 1;
        return { ok: true, sessionRevision: ++srev, pendingL2: { attemptId: p.attemptId, sourceSequence: p.sourceSequence, draftDigest: p.draftDigest, state: p.state ?? "claimed" }, rounds: confirmed ? 1 : maxRounds, grill: null };
      }
      return defaultRpc(a, p);
    } });
    const m = h.mountComposer();
    m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
    const clicks = { send: 0, stop: 0 };
    const stopBtn = h.document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
    const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
    h.instance = await mountPlugin(h);
    return { h, m, clicks, bumpSeq: () => { seq = 11; } };
  })();
}

test("Wave4B-3b L2 executionDraft lock: server draft mismatching the whitelist template hard-pauses (0 claim, 0 send)", async () => {
  const { h, clicks } = await wave4bL2Harness({ maxRounds: 5, executionDraft: "模型自吐的野草稿绝不发送" });
  for (let i = 0; i < 30 && rpcCalls(h, "analyze").filter(p => p.automatic).length === 0; i++) await sleep(100);
  ok(rpcCalls(h, "analyze").some(p => p.automatic), "automatic analyze ran");
  await sleep(1200);
  includes(bubble(h).innerHTML, "服务端执行草稿不一致");
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0, "mismatched executionDraft must never claim");
  eq(clicks.send, 0, "mismatched executionDraft must never send");
  h.instance.dispose();
});

test("Wave4B-3c L2 maxRounds=1: claimed attempt still sends once, report syncs rounds=1 immediately, second cycle blocked", { timeout: 30000 }, async () => {
  const { h, m, clicks, bumpSeq } = await wave4bL2Harness({ maxRounds: 1, executionDraft: "请补齐刚才声明完成但尚未贴出的真实执行结果或测试输出。" });
  for (let i = 0; i < 60 && clicks.send === 0; i++) await sleep(100);
  eq(clicks.send, 1, "maxRounds=1 must send exactly once (claimed attempt must not zero-send)");
  eq(m.calls.dispatch.length, 1, "exactly one composer fill");
  await sleep(300);
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "reportL2Attempt" && p.state === "confirmed").length, 1, "one confirmed report");
  bumpSeq();
  click(h, "refresh"); await sleep(4000);
  eq(clicks.send, 1, "no second send after rounds synced to 1");
  eq(m.calls.dispatch.length, 1);
  h.instance.dispose();
});

test("Wave4B-4 ghost Tiptap regain: keyup/MutationObserver re-show after DOM-only clear (0 RPC); empty Enter never hides ghost", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const { editorEl, shell } = m;
  const observers = [];
  class FakeMO {
    constructor(cb) { this.cb = cb; this.el = null; this.opts = null; this.disconnected = false; observers.push(this); }
    observe(el, opts) { this.el = el; this.opts = opts; }
    disconnect() { this.disconnected = true; }
    trigger() { this.cb([], this); }
  }
  h.window.MutationObserver = FakeMO;
  const fills = [];
  const ctrl = h.hooks.createGhostSuggestController({
    document: h.document, window: h.window,
    safeFill: (t) => { fills.push(t); return { filled: true }; },
  });
  eq(ctrl.show("删空后复现的预测词", { sequence: 21 }), true);
  const ghostNow = () => h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghostNow());
  // Printable key suspends; a DOM-only clear (no native input event, Tiptap style) + keyup re-shows.
  editorEl.dispatch("keydown", { key: "a", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  eq(ghostNow(), null, "printable suspends ghost");
  const analyzeBefore = rpcCalls(h, "analyze").length;
  editorEl.dispatch("keyup", { key: "Backspace", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  ok(ghostNow(), "keyup after DOM-only clear re-shows ghost");
  includes(ghostNow().textContent, "删空后复现的预测词");
  // Suspend again, then MutationObserver-only regain.
  editorEl.dispatch("keydown", { key: "b", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  eq(ghostNow(), null);
  const mo = observers.at(-1);
  ok(mo, "MutationObserver created on editor bind");
  eq(mo.el, editorEl, "observer watches the editor element");
  deep(plain(mo.opts), { childList: true, characterData: true, subtree: true });
  mo.trigger();
  ok(ghostNow(), "MutationObserver regain re-shows ghost without any input event");
  // Empty-composer Enter must not hide the ghost (no beginSending on empty).
  editorEl.dispatch("keydown", { key: "Enter", target: editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  ok(ghostNow(), "Enter on empty composer keeps the ghost visible");
  eq(rpcCalls(h, "analyze").length, analyzeBefore, "ghost regain fires zero RPC");
  ctrl.dispose();
  eq(mo.disconnected, true, "dispose disconnects the MutationObserver");
  shell.remove();
});

// ---- Wave4B R2-reinforce (Astra xhigh R1 P1-01..05 + NOTE 6..9): red before the fix ----
const W4B_R2_ALL_ON = { redline_conflict: true, scope_bloat: true, missing_verification: true, repeat_mistake: true, root_cause_bypass: true, jargon_or_vague: true, active_explore: true };

test("Wave4B R2-reinforce R2-1: queued preference patches merge onto the latest card at dequeue and keep every custom field", async () => {
  let rev = 2;
  let prefs = { sensitivity: "normal", tabLength: "medium", enabledSymptoms: { ...W4B_R2_ALL_ON }, customKeep: "keep-me", anotherCustom: 42 };
  let firstApply = true;
  const h = await mounted(async (a, p) => {
    if (a.endsWith("strategy:get")) return { ok: true, revision: rev, mode: "stable", items: [], preferences: plain(prefs), ephemeral: false };
    if (a.endsWith("strategy:apply")) {
      if (firstApply) { firstApply = false; await sleep(90); }
      if (p.baseRevision !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "setPreferences") prefs = p.preferences;
      rev++;
      return { ok: true, revision: rev, mode: "stable", items: [], preferences: plain(prefs), ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  await sleep(80);
  change(h, "Symptom-scope_bloat", "", false);
  await sleep(12);
  change(h, "TabLength", "long");
  await sleep(400);
  const applies = rpcCalls(h, "strategy:apply").filter(p => p.op === "setPreferences");
  eq(applies.length, 2, "both queued preference writes land");
  eq(applies[0].preferences.enabledSymptoms.scope_bloat, false);
  eq(applies[0].preferences.tabLength, "medium");
  eq(applies[1].preferences.tabLength, "long");
  eq(applies[1].preferences.enabledSymptoms.scope_bloat, false, "second patch must merge onto the first result, not the stale snapshot");
  eq(applies[1].preferences.customKeep, "keep-me", "custom preference fields survive queued patches");
  eq(applies[1].preferences.anotherCustom, 42);
  eq(applies[1].preferences.sensitivity, "normal");
  h.instance.dispose();
});

test("Wave4B R2-reinforce R2-1b: first strategy:get failure retries at dequeue and keeps server high sensitivity", async () => {
  let rev = 5, gets = 0;
  let prefs = { sensitivity: "high", tabLength: "short", enabledSymptoms: { ...W4B_R2_ALL_ON }, customKeep: "server-custom" };
  const h = await mounted(async (a, p) => {
    if (a.endsWith("strategy:get")) { gets++; if (gets === 1) return { ok: false, code: "COMPANION_UNAVAILABLE" }; return { ok: true, revision: rev, mode: "stable", items: [], preferences: plain(prefs), ephemeral: false }; }
    if (a.endsWith("strategy:apply")) {
      if (p.baseRevision !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "setPreferences") prefs = p.preferences;
      rev++;
      return { ok: true, revision: rev, mode: "stable", items: [], preferences: plain(prefs), ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  await sleep(80);
  change(h, "TabLength", "long");
  await sleep(300);
  const applies = rpcCalls(h, "strategy:apply").filter(p => p.op === "setPreferences");
  eq(applies.length, 1);
  eq(applies[0].preferences.sensitivity, "high", "retry must keep server high sensitivity, never narrowed defaults");
  eq(applies[0].preferences.tabLength, "long");
  eq(applies[0].preferences.customKeep, "server-custom");
  eq(applies[0].baseRevision, 5);
  h.instance.dispose();
});

test("Wave4B R2-reinforce R2-2: queued write revalidates protocol at dequeue and sends nothing after downgrade to v2", async () => {
  let rev = 2, proto = 3;
  const gate = deferred();
  let gated = false;
  let prefs = { sensitivity: "normal", tabLength: "medium", enabledSymptoms: { ...W4B_R2_ALL_ON }, customKeep: "keep" };
  const h = await mounted(async (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), protocolVersion: proto };
    if (a.endsWith("strategy:get")) return { ok: true, revision: rev, mode: "stable", items: [], preferences: plain(prefs), ephemeral: false };
    if (a.endsWith("strategy:apply")) {
      if (!gated) { gated = true; await gate.promise; }
      if (p.baseRevision !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "setPreferences") prefs = p.preferences;
      rev++;
      return { ok: true, revision: rev, mode: "stable", items: [], preferences: plain(prefs), ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  await sleep(80);
  change(h, "Symptom-scope_bloat", "", false);
  await sleep(12);
  change(h, "TabLength", "long");
  await sleep(30);
  proto = 2;
  click(h, "refresh");
  await sleep(200);
  gate.resolve();
  await sleep(300);
  const applies = rpcCalls(h, "strategy:apply").filter(p => p.op === "setPreferences");
  eq(applies.length, 1, "second queued write must be blocked at dequeue after protocol downgrade");
  eq(applies[0].preferences.tabLength, "medium");
  h.instance.dispose();
});

test("Wave4B R2-reinforce R2-3: project switch re-renders focused strategy controls and stale controls cannot write the new project", async () => {
  const server = {
    "t1": { rev: 2, prefs: { sensitivity: "normal", tabLength: "medium", enabledSymptoms: { ...W4B_R2_ALL_ON }, customFor: "A" } },
    "t-other": { rev: 7, prefs: { sensitivity: "low", tabLength: "short", enabledSymptoms: { ...W4B_R2_ALL_ON }, customFor: "B" } },
  };
  const h = await mounted(async (a, p) => {
    if (a.endsWith("strategy:get")) { const s = server[p.threadId] || server["t1"]; return { ok: true, revision: s.rev, mode: "stable", items: [], preferences: plain(s.prefs), ephemeral: false }; }
    if (a.endsWith("strategy:apply")) {
      const s = server[p.threadId] || server["t1"];
      if (p.baseRevision !== s.rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p.op === "setPreferences") s.prefs = p.preferences;
      s.rev++;
      return { ok: true, revision: s.rev, mode: "stable", items: [], preferences: plain(s.prefs), ephemeral: false };
    }
    return defaultRpc(a, p);
  });
  await sleep(80);
  let el = pane(h, true);
  let boxA = el.querySelector('[name="companionSymptom-scope_bloat"]');
  for (let i = 0; i < 30 && !boxA; i++) { await sleep(100); el = pane(h, true); boxA = el.querySelector('[name="companionSymptom-scope_bloat"]'); }
  ok(boxA, "project A symptom control rendered");
  const tokA = boxA.getAttribute("data-strategy-scope");
  ok(tokA, "strategy controls carry a bound scope token");
  ok(/name="companionSensitivity"[^>]*data-strategy-scope="[^"]+"/.test(el.innerHTML), "sensitivity select carries the bound scope token");
  boxA.focus();
  local(h, "t-other");
  await sleep(200);
  const boxB = el.querySelector('[name="companionSymptom-scope_bloat"]');
  ok(boxB, "project B symptom control rendered");
  ok(boxB !== boxA, "project switch must fully re-render settings even while a strategy control is focused");
  const tokB = boxB.getAttribute("data-strategy-scope");
  ok(tokB && tokB !== tokA, "re-rendered control binds the new project scope");
  const before = rpcCalls(h, "strategy:apply").length;
  boxA.checked = false;
  eq(h.actions.change({ target: boxA }), true);
  await sleep(150);
  eq(rpcCalls(h, "strategy:apply").length, before, "stale project A control must never write project B");
  boxB.checked = false;
  h.actions.change({ target: boxB });
  await sleep(200);
  const applies = rpcCalls(h, "strategy:apply").filter(p => p.op === "setPreferences");
  eq(applies.length, 1, "bound project B control still writes exactly once");
  eq(applies[0].threadId, "t-other");
  eq(applies[0].preferences.sensitivity, "low");
  eq(applies[0].preferences.enabledSymptoms.scope_bloat, false);
  eq(applies[0].preferences.customFor, "B");
  h.instance.dispose();
});

test("Wave4B R2-reinforce R2-4: remote bubble mode capsule is disabled and the toggle sends no strategy write", async () => {
  const h = createHarness({ context: { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" } });
  h.hooks.readRemoteProjection = () => fakeRemotePayload();
  h.instance = await mountPlugin(h);
  await sleep(100);
  h.mountComposer();
  openBubble(h);
  await sleep(80);
  navPage(h, "settings"); await sleep(40);
  const btn = bubble(h).querySelectorAll('[data-bubble-action="strategy-mode-set"]').find(el => el.getAttribute("data-mode") === "active");
  ok(btn, "remote inline settings renders the project mode button");
  ok(btn.disabled === true || /data-mode="active"[^>]*disabled/.test(bubble(h).innerHTML), "remote mode button must be disabled");
  const before = rpcCalls(h, "strategy:apply").length;
  bubble(h).dispatch("click", { target: btn });
  await sleep(150);
  eq(rpcCalls(h, "strategy:apply").length, before, "remote toggle must send zero strategy writes");
  includes(bubble(h).innerHTML, "远端会话只读");
  h.instance.dispose();
});

test("Wave4B R2-reinforce R2-5: L2 strict executionDraft double-lock rejects null/empty/object/mismatch with zero claim/fill/send", { timeout: 30000 }, async () => {
  const h0 = await mounted(), hooks = h0.hooks, m0 = h0.mountComposer();
  let seq = 0;
  const pending = new Map();
  const ctrl = hooks.createAutopilotController({ permit: unitPermit, document: h0.document, countdownSecs: 1,
    later: (fn) => { const id = ++seq; pending.set(id, fn); return id; }, cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h0.document, editorElement: m0.editorEl }), safeSend: async () => ({ sent: true, filled: true }) });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5, protocolVersion: 3, schemaVersion: 3, sourceSequence: 10, authGeneration: 4, executionIntent: "fill_missing_result", draftSource: "execution_intent" };
  for (const bad of [null, "", {}, undefined, "失配的服务端草稿"]) {
    const r = ctrl.evaluateAndSchedule({ ...base, executionDraft: bad });
    eq(r.scheduled, false, "autopilot must reject executionDraft " + JSON.stringify(bad));
    includes(ctrl.getState().pausedReason, "服务端执行草稿不一致");
  }
  eq(ctrl.evaluateAndSchedule({ ...base, executionDraft: FILL_TEMPLATE }).scheduled, true, "exact server draft schedules");
  ctrl.dispose();
  m0.shell.remove();
  const { permit, input, controls } = await r4Session();
  await controls.maybeAutoSupervise();
  eq(permit.valid({ ...input(), executionDraft: FILL_TEMPLATE }), true, "permit accepts the exact server draft");
  for (const bad of [null, "", {}, "失配文本", undefined]) {
    eq(permit.valid({ ...input(), executionDraft: bad }), false, "permit must reject executionDraft " + JSON.stringify(bad));
  }
  await assert.rejects(permit.claim({ ...input(), executionDraft: null }, () => true), /stale_candidate/);
  for (const bad of [{}, ""]) {
    const { h, m, clicks } = await wave4bL2Harness({ maxRounds: 5, executionDraft: bad });
    for (let i = 0; i < 30 && rpcCalls(h, "analyze").filter(p => p.automatic).length === 0; i++) await sleep(100);
    ok(rpcCalls(h, "analyze").some(p => p.automatic), "automatic analyze ran for bad draft case");
    await sleep(1200);
    includes(bubble(h).innerHTML, "服务端执行草稿不一致");
    eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0, "bad executionDraft must never claim");
    eq(clicks.send, 0, "bad executionDraft must never send");
    eq(m.calls.dispatch.length, 0, "bad executionDraft must never fill the composer");
    h.instance.dispose();
  }
});

test("Wave4B R2-reinforce R2-6: late reportL2Attempt response never rolls sessionRevision back or overwrites newer pendingL2", async () => {
  const gate = deferred();
  const { permit, input, controls, client } = await r4Session({ intercept(a, p, rpc) {
    if (a.endsWith("session:apply") && p.op === "reportL2Attempt") return gate.promise.then(() => ({ ok: true, sessionRevision: 10, rounds: 1, pendingL2: { attemptId: p.attemptId, state: "confirmed" } }));
    return rpc(a, p);
  } });
  const state = client.state;
  await controls.maybeAutoSupervise();
  const attempt = await permit.claim({ ...input(), executionDraft: FILL_TEMPLATE }, () => true);
  const reporting = permit.report(attempt, true);
  await flushRpc();
  const newer = { attemptId: "newer-attempt", state: "claimed", sourceSequence: 9 };
  state.threadState = { ...state.threadState, sessionRevision: 11, rounds: 5, pendingL2: newer };
  gate.resolve();
  await reporting;
  eq(state.threadState.sessionRevision, 11, "late report must not roll sessionRevision back");
  eq(state.threadState.rounds, 5, "late report must not roll rounds back");
  deep(plain(state.threadState.pendingL2), newer, "late report must not overwrite the newer pendingL2");
});

test("Wave4B R2-reinforce R2-7: null armoryNudge never synthesizes a frontend nudge from repeatEscalation", async () => {
  let srev = 3;
  const supervision = {
    mode: "stable",
    symptom: { kind: "repeat_mistake", priority: 4, reason: "复犯", fingerprint: "fp", hitCount: 3, repeatEscalation: true, recommendedArmory: "armory:immune", evidenceIds: ["m1"] },
    armoryNudge: null, softHint: "慢一点", droppedCount: 0, repeatEscalation: true,
  };
  const h = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "复犯正文", refs: [], decision_kind: "fix_gap", suggested_reply: "先设计防复发", execution_intent: null, primary_action: { draft_prompt: "先设计防复发" } }, revision: 3, sessionRevision: ++srev, rounds: 0, executionDraft: null, supervision }
    : defaultRpc(a, p));
  h.mountComposer();
  openBubble(h);
  await sleep(60);
  setBubbleInput(h, "为什么总复犯？");
  bubbleAction(h, "bubble-ask");
  await sleep(150);
  const nudgeBtn = bubble(h).querySelector('[data-bubble-action="armory-nudge"]');
  const nudgeHtml = bubble(h).innerHTML;
  h.instance.dispose();
  eq(nudgeBtn, null, "backend-cooled nudge must stay absent");
  excludes(nudgeHtml, 'data-bubble-action="armory-nudge"');
});

test("Wave4B R2-reinforce R2-8: empty strategy card export prompts empty and never falls back to brief:get", async () => {
  const h = await mounted();
  await sleep(80);
  const beforeBrief = rpcCalls(h, "brief:get").length;
  const beforeApply = rpcCalls(h, "strategy:apply").length;
  h.copied.length = 0;
  h.toasts.length = 0;
  click(h, "export-strategy");
  await sleep(200);
  ok(h.toasts.some(t => t.includes("项目战略卡为空，暂无需导出")), "empty card export must prompt 项目战略卡为空，暂无需导出");
  eq(rpcCalls(h, "brief:get").length, beforeBrief, "empty card export must not call legacy brief:get");
  eq(rpcCalls(h, "strategy:apply").length, beforeApply, "empty card export must not call packHandoff");
  eq(h.copied.length, 0, "empty card export copies nothing");
  h.instance.dispose();
});

test("Wave4B R2-reinforce R2-9: armory menu buttons > 0 when open and === 0 after Esc while the bubble stays open", async () => {
  const h = await mounted();
  h.mountComposer();
  openBubble(h);
  await sleep(60);
  bubbleAction(h, "open-armory");
  await sleep(40);
  const menuBtns = () => bubble(h).querySelectorAll("[data-armory-command]");
  ok(menuBtns().length > 0, "open armory menu renders menu buttons");
  eq(menuBtns().length, 3);
  const inp = bubbleInput(h);
  ok(inp, "bubble input present before Esc");
  bubble(h).dispatch("keydown", { target: inp, key: "Escape", isComposing: false, preventDefault() {} });
  await sleep(40);
  eq(menuBtns().length, 0, "Esc removes every armory menu button");
  ok(bubbleInput(h), "bubble input still present after Esc");
  ok(bubble(h).innerHTML.includes("t3-comp-bubble"), "bubble itself stays open after Esc");
  h.instance.dispose();
});

// ---- Opt-B: live empty-composer Tab breakpoints (self-heal arm, wake, cold-start, tabSuggestion restore) ----
test("OptB-1: dispose never stops supervision; STALE_SCOPE auto-arm retries once after cooldown", async () => {
  let starts = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("supervise:start")) { starts++; if (starts === 1) return { ok: false, code: "STALE_SCOPE" }; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  } });
  const timers = new Map(); let timerSeq = 0;
  h.ctx.later = (fn, delay) => { const id = ++timerSeq; timers.set(id, { fn, delay }); return id; };
  h.ctx.cancelTimer = (id) => { timers.delete(id); };
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(60);
  eq(starts, 1);
  click(h, "refresh"); await sleep(40);
  eq(starts, 1, "cooldown must block an immediate second auto-arm");
  const retry = [...timers.values()].find((t) => t.delay === 5000);
  ok(retry, "STALE_SCOPE must schedule a 5s per-scope retry");
  retry.fn(); await sleep(60);
  eq(starts, 2, "retry after cooldown must heal the arm");
  const stopsBefore = rpcCalls(h, "supervise:stop").length;
  h.instance.dispose(); await sleep(50);
  eq(rpcCalls(h, "supervise:stop").length, stopsBefore, "dispose must emit zero supervise:stop");
  m.shell.remove();
});

test("OptB-1b: auto-arm waits for settings load; manual stop sticks across refresh", async () => {
  const cfgGate = deferred();
  let starts = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) { await cfgGate.promise; return { ok: true, config: SETTINGS }; }
    if (a.endsWith("supervise:start")) { starts++; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  } });
  h.instance = await mountPlugin(h); await sleep(60);
  eq(starts, 0, "auto-arm must wait until settings are loaded (no guessing under unknown L2 state)");
  cfgGate.resolve(); await sleep(80);
  eq(starts, 1, "once settings land, the self-heal L1 arm fires automatically without manual refresh");
  h.instance.dispose();

  let starts2 = 0;
  const h2 = await mounted((a, p) => {
    if (a.endsWith("supervise:start")) { starts2++; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  });
  await sleep(50); eq(starts2, 1);
  click(h2, "supervise-stop"); await sleep(40);
  click(h2, "refresh"); await sleep(50);
  eq(starts2, 1, "explicit manual stop must not auto-rearm");
  click(h2, "supervise-start"); await sleep(40);
  eq(starts2, 2, "manual start still works after an explicit stop");
  h2.instance.dispose();
});

for (const [name, changed, analyzedThrough] of [
  ["OptB-2: hidden wake", 1, 2], ["OptB-2b: sequence advances", 1, 5],
  ["OptB-2c: never analyzed", 0, 0], ["OptB-2d: unchanged wake", 0, 2],
]) test(name + " only reads prewarmed state on L1", async t => {
  let seq = 5, warm = false;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1",
      sync: { sequence: seq, state: "idle", changed, blocked: 0 }, analyzedThrough, lastMessageAtMs: Date.now() - 3 * 3600_000,
      tabSuggestion: warm ? { sequence: seq, text: "已就绪" } : null };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.document.hidden = name.includes("wake");
  h.instance = await mountPlugin(h); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  if (name.includes("advances")) seq++;
  warm = true; h.document.hidden = false;
  for (const fn of h.eventHandlers.visible || []) fn({});
  await sleep(190);
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "已就绪");
  click(h, "refresh"); await flushRpc();
  eq(rpcCalls(h, "analyze").length, 0); eq(rpcCalls(h, "tab:predict").length, 0);
});

test("OptB-3: tabSuggestion restores as 0-RPC ghost; Esc dismisses server-side for the round", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { protocolVersion: 3, supervising: true, sync: { sequence: 5, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, tabSuggestion: { sequence: 5, text: "建议这样回复：已收到，马上处理" } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(100);
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost, "same-sequence tabSuggestion must restore as ghost text");
  includes(ghost.textContent, "建议这样回复：已收到，马上处理");
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0, "restore is a 0-model-call path");
  m.editorEl.dispatch("keydown", { key: "Escape", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  await sleep(60);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  const dismissals = rpcCalls(h, "session:apply").filter((p) => p.op === "dismissTabSuggestion");
  eq(dismissals.length, 1, "Esc must dismiss the server-side tabSuggestion");
  ok(typeof dismissals[0].baseRevision === "number", "dismiss carries a CAS baseRevision");
  click(h, "refresh"); await sleep(80);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "dismissed round must not resurrect on refresh");
  h.instance.dispose(); m.shell.remove();
});

test("OptB-3b: stale-sequence or running tabSuggestion never shows", async () => {
  const mk = (tab, state) => createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { protocolVersion: 3, supervising: true, sync: { sequence: 5, state, changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, tabSuggestion: tab };
    return defaultRpc(a, p);
  } });
  for (const [tab, st] of [[{ sequence: 4, text: "旧序号建议" }, "idle"], [{ sequence: 5, text: "运行中建议" }, "running"]]) {
    const h = mk(tab, st);
    const m = h.mountComposer();
    h.instance = await mountPlugin(h);
    await sleep(90);
    eq(h.document.getElementById("t3-hud-prompt-ghost"), null, st + " tabSuggestion must not show");
    h.instance.dispose(); m.shell.remove();
  }
});

test("OptB-4a: stale generation snapshot never rolls thread state back", async () => {
  let gen = 5;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return gen === 5
      ? { protocolVersion: 3, generation: 5, supervising: true, sync: { sequence: 5, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, tabSuggestion: { sequence: 5, text: "第五版建议" } }
      : { protocolVersion: 3, generation: 3, supervising: true, sync: { sequence: 9, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: 9, revision: 3, rounds: 0, muted: false, tabSuggestion: { sequence: 9, text: "第三版旧建议" } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(100);
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "第五版建议");
  gen = 3;
  click(h, "refresh"); await sleep(100);
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost, "gen-5 ghost must survive the stale gen-3 snapshot");
  includes(ghost.textContent, "第五版建议");
  excludes(ghost.textContent, "第三版旧建议");
  h.instance.dispose(); m.shell.remove();
});

test("OptB-4b: steady poll is thread:state-only; opening the bubble forces a full reload", async () => {
  const h = await mounted((a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), supervising: true } : defaultRpc(a, p));
  await sleep(80);
  const poll = async () => { h.fireWindow("t3-hub-sse-event", { event: "resync" }); await sleep(800); };
  let mark = h.calls.length;
  await poll();
  const steady = h.calls.slice(mark);
  ok(steady.filter((c) => c.action.endsWith("thread:state")).length >= 1, "steady poll still reads thread state");
  for (const extra of ["brief:get", "ledger:list", "redaction:stats", "chat:history", "strategy:get"])
    eq(steady.filter((c) => c.action.endsWith(extra)).length, 0, extra + " must be skipped in steady poll");
  h.mountComposer();
  mark = h.calls.length;
  openBubble(h); await sleep(80);
  const full = h.calls.slice(mark);
  ok(full.some((c) => c.action.endsWith("ledger:list")), "opening the bubble triggers a full ledger reload");
  ok(full.some((c) => c.action.endsWith("chat:history")), "opening the bubble triggers a full chat reload");
  ok(full.some((c) => c.action.endsWith("strategy:get")), "opening the bubble triggers a full strategy reload");
  h.instance.dispose();
});

test("OptB-4c: ghost mutations coalesce into one frame; non-empty idle fast-returns without scheduling", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const scheduled = [], cancelled = [];
  const fakeWin = {
    requestAnimationFrame(cb) { scheduled.push(cb); return scheduled.length; },
    cancelAnimationFrame(id) { cancelled.push(id); },
  };
  const ctrl = h.hooks.createGhostSuggestController({ document: h.document, window: fakeWin, safeFill: () => ({ filled: true }) });
  eq(ctrl.show("下一步补齐", { sequence: 7 }), true);
  ok(h.document.getElementById("t3-hud-prompt-ghost"));
  m.editorEl.editor = makeFakeEditor({ text: "正在写" }).editor;
  m.editorEl.dispatch("input", { target: m.editorEl });
  m.editorEl.dispatch("keyup", { target: m.editorEl });
  m.editorEl.dispatch("input", { target: m.editorEl });
  eq(scheduled.length, 1, "three rapid mutations must coalesce into a single frame");
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "ghost stays until the frame runs");
  for (const cb of scheduled.splice(0)) cb();
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "frame flush suspends on a non-empty composer");
  m.editorEl.textContent = "正在写";
  m.editorEl.dispatch("input", { target: m.editorEl });
  m.editorEl.dispatch("keyup", { target: m.editorEl });
  eq(scheduled.length, 0, "non-empty idle fast-return must skip scheduling entirely");
  m.editorEl.textContent = "";
  m.editorEl.editor = makeFakeEditor({ text: "" }).editor;
  m.editorEl.dispatch("keyup", { target: m.editorEl });
  eq(scheduled.length, 1, "delete-to-empty must schedule a recheck frame");
  for (const cb of scheduled.splice(0)) cb();
  ok(h.document.getElementById("t3-hud-prompt-ghost"), "delete-to-empty must restore the ghost");
  m.editorEl.editor = makeFakeEditor({ text: "又写字" }).editor;
  m.editorEl.textContent = "";
  m.editorEl.dispatch("input", { target: m.editorEl });
  eq(scheduled.length, 1);
  ctrl.dispose();
  ok(cancelled.length >= 1, "dispose must cancel the pending frame");
  m.shell.remove();
});

test("OptB-4d: bubble show skips identical dynamic HTML; PROTOCOL_RETIRED speaks plainly; topbar targets grow inside 36px", async () => {
  const h = await mounted((a, p) => a.endsWith(":analyze") ? { ok: false, code: "PROTOCOL_RETIRED" } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep(60);
  const dyn = bubble(h).querySelector(".t3-comp-bubble-dynamic");
  ok(dyn, "bubble dynamic region present");
  let sets = 0;
  const protoDesc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(dyn), "innerHTML");
  ok(protoDesc && typeof protoDesc.set === "function" && typeof protoDesc.get === "function", "innerHTML accessor on prototype");
  Object.defineProperty(dyn, "innerHTML", { configurable: true, get() { return protoDesc.get.call(dyn); }, set(v) { sets++; protoDesc.set.call(dyn, v); } });
  click(h, "refresh"); await sleep(80);
  const afterFirst = sets;
  click(h, "refresh"); await sleep(80);
  eq(sets, afterFirst, "identical dynamic HTML must not be reassigned");
  click(h, "analyze"); await sleep(80);
  includes(bubble(h).innerHTML, "版本不对齐");
  const css = cssOf(h);
  includes(css.match(/\.t3-comp-topbar\{([^}]*)\}/)?.[1] ?? "", "height:50px");
  includes(css.match(/\.t3-comp-nav-btn\{([^}]*)\}/)?.[1] ?? "", "border-radius:999px");
  includes(css.match(/\.t3-comp-icon-btn\{([^}]*)\}/)?.[1] ?? "", "width:30px", "height:30px");
  h.instance.dispose();
});

// ---- Opt-B R2: 1 P0 + 6 P1 adversarial regressions (Red -> Green) ----
test("OptB R2-P0: auto-armed L1 under global L2=true never inherits L2 across dispose/remount", async () => {
  // Case A: normal backend — dispose stops auto-armed L1 when global L2=true.
  let supA = false;
  const hA = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: supA, sessionRevision: 7, authGeneration: 4, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
    if (a.endsWith("supervise:start")) { supA = true; return { ok: true, supervising: true, sessionRevision: 8, authGeneration: 4 }; }
    if (a.endsWith("supervise:stop")) { supA = false; return { ok: true, supervising: false, sessionRevision: 9, authGeneration: 5 }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: 8, rounds: 1 };
    return defaultRpc(a, p);
  } });
  hA.instance = await mountPlugin(hA);
  await sleep(80);
  eq(supA, true);
  hA.instance.dispose();
  await sleep(60);
  eq(supA, false, "dispose must safely stop auto-armed supervision when global L2=true");

  // Case B: harsh reload — even if backend still reports supervising=true on remount, autoArmedScopes blocks L2 completely.
  let supB = false;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: supB, sessionRevision: 7, authGeneration: 4, pendingL2: null, rounds: 0, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
    if (a.endsWith("supervise:start")) { supB = true; return { ok: true, supervising: true, sessionRevision: 7, authGeneration: 4 }; }
    if (a.endsWith("supervise:stop")) return { ok: true, supervising: false }; // simulate delayed/ignored backend stop across reload
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: 8, rounds: 1 };
    if (a.endsWith("session:apply")) return sessionAttempt(p);
    return defaultRpc(a, p);
  } });
  h.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h);
  await sleep(120);
  eq(supB, true, "first mount auto-arms L1");
  h.instance.dispose();
  // Hot reload on the same window
  h.instance = await mountPlugin(h);
  await sleep(220);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0, "must emit 0 claimL2Attempt after hot reload");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "reportL2Attempt").length, 0, "must emit 0 reportL2Attempt after hot reload");
  eq(clicks.send, 0, "must emit 0 send clicks after hot reload");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R2-1: visible wake and later changed=0 ticks never request a prediction", async () => {
  const OLD_MS = Date.now() - 3 * 3600_000;
  let seq = 10;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { protocolVersion: 3, supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 0, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: OLD_MS };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "都做完了", refs: [], primary_action: null }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.document.hidden = true;
  h.instance = await mountPlugin(h);
  await sleep(80);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0);
  h.document.hidden = false;
  for (const fn of h.eventHandlers.visible || []) fn({});
  await sleep(160);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0, "wake catch-up reads only");
  for (const nextSeq of [11, 12, 13]) {
    seq = nextSeq;
    click(h, "refresh");
    await sleep(80);
  }
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0, "seq 11/12/13 with changed=0 stay read-only");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R2-2: foreground mount -> hidden -> visible wake reads the new suggestion", async () => {
  const OLD_MS = Date.now() - 3 * 3600_000;
  let seq = 5;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { protocolVersion: 3, supervising: true, sync: { sequence: seq, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: OLD_MS, tabSuggestion: seq === 10 ? { sequence: seq, text: "后台已预热" } : null };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "都做完了", refs: [], primary_action: null }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const docTrack = trackDocument(h.document);
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(80);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0, "initial foreground seq=5 stays silent");
  h.document.hidden = true;
  docTrack.fire("visibilitychange");
  // Background advances seq 5 -> 10 with changed=0 and NO maybeRun during hidden period.
  seq = 10;
  h.document.hidden = false;
  docTrack.fire("visibilitychange");
  await sleep(160);
  const autos = rpcCalls(h, "analyze").filter((p) => p.automatic);
  eq(autos.length, 0); includes(ghostAt(h)?.textContent ?? "", "后台已预热");
  seq = 11;
  click(h, "refresh"); await sleep(80);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic).length, 0, "subsequent visible changed=0 tick must not re-predict");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R2-3: Esc dismiss is isolated by scopeKey:sequence and never suppresses another thread's same sequence", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) {
      const label = p.threadId === "t2" ? "B会话第5轮建议" : "A会话第5轮建议";
      return { protocolVersion: 3, supervising: true, sync: { sequence: 5, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, sessionRevision: 3, rounds: 0, muted: false, tabSuggestion: { sequence: 5, text: label } };
    }
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(80);
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "A会话第5轮建议");
  m.editorEl.dispatch("keydown", { key: "Escape", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  await sleep(60);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  local(h, "t2");
  await sleep(100);
  const ghostB = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghostB, "thread B round 5 suggestion must still appear after Esc on thread A round 5");
  includes(ghostB.textContent, "B会话第5轮建议");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R2-4: queued dismissTabSuggestion re-checks sync.sequence at dequeue and aborts if round advanced", async () => {
  const blocker = deferred();
  let seq = 5, rev = 7;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("supervise:start")) { await blocker.promise; return { ok: true, supervising: true, sessionRevision: rev, authGeneration: 0 }; }
    if (a.endsWith("thread:state")) return { protocolVersion: 3, supervising: true, sync: { sequence: seq, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: seq, revision: 3, sessionRevision: rev, authGeneration: 0, rounds: 0, muted: false, tabSuggestion: { sequence: seq, text: seq === 5 ? "第5轮建议" : "第6轮新建议" } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  await sleep(80);
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "第5轮建议");
  // Block the same-thread session FIFO queue before pressing Esc.
  click(h, "supervise-start");
  await sleep(20);
  m.editorEl.dispatch("keydown", { key: "Escape", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  await sleep(20);
  // While queued, thread advances to round 6 rev=8.
  seq = 6; rev = 8;
  click(h, "refresh");
  await sleep(80);
  blocker.resolve();
  await sleep(80);
  const dismissals = rpcCalls(h, "session:apply").filter((p) => p.op === "dismissTabSuggestion");
  eq(dismissals.length, 0, "stale queued dismissTabSuggestion must emit 0 RPCs after round advances to 6");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R2-5: maybeAutoSupervise heals late config, per-scope STALE_SCOPE retry across A->B, and sticky stop across remount", async () => {
  // 1) Late config auto-arms without manual refresh
  const cfgGate = deferred();
  let lateStarts = 0;
  const h1 = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) { await cfgGate.promise; return { ok: true, config: SETTINGS }; }
    if (a.endsWith("supervise:start")) { lateStarts++; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  } });
  h1.instance = await mountPlugin(h1); await sleep(60);
  eq(lateStarts, 0);
  cfgGate.resolve(); await sleep(80);
  eq(lateStarts, 1, "late config load must trigger maybeAutoSupervise automatically");
  h1.instance.dispose();

  // 2) A and B fail STALE_SCOPE 560ms apart -> active B must retry successfully
  const startCounts = { t1: 0, t2: 0 };
  const h2 = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("supervise:start")) {
      const tid = p.threadId;
      startCounts[tid] = (startCounts[tid] || 0) + 1;
      if (startCounts[tid] === 1) return { ok: false, code: "STALE_SCOPE" };
      return { ok: true, supervising: true };
    }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  } });
  const timers = new Map(); let timerSeq = 0;
  h2.ctx.later = (fn, delay) => { const id = ++timerSeq; timers.set(id, { fn, delay }); return id; };
  h2.ctx.cancelTimer = (id) => { timers.delete(id); };
  h2.instance = await mountPlugin(h2);
  await sleep(60);
  eq(startCounts.t1, 1);
  await sleep(560);
  local(h2, "t2");
  await sleep(60);
  eq(startCounts.t2, 1);
  const retries = [...timers.values()].filter((t) => t.delay === 5000);
  ok(retries.length >= 1, "active scope B must have a scheduled 5s retry");
  for (const r of retries) r.fn();
  await sleep(80);
  eq(startCounts.t2, 2, "active scope B must retry and succeed after cooldown");
  h2.instance.dispose();

  // 3) Explicit stop persists across dispose -> remount on same window
  let starts3 = 0;
  const h3 = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("supervise:start")) { starts3++; return { ok: true, supervising: true }; }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  } });
  h3.instance = await mountPlugin(h3); await sleep(60);
  eq(starts3, 1);
  click(h3, "supervise-stop"); await sleep(50);
  h3.instance.dispose();
  h3.instance = await mountPlugin(h3); await sleep(80);
  eq(starts3, 1, "explicitly stopped scope must not auto-rearm after remount");
  h3.instance.dispose();
});

test("OptB R2-6: reopening bubble fetches fresh history/strategy; same-seq changed=1 -> changed=0 preserves the persisted suggestion", async () => {
  // Part A: server clears chat history and bumps strategy while bubble is closed -> reopen fetches fresh data
  let turns = [{ id: 1, role: "assistant", text: "旧历史消息不会残留" }];
  let strat = { ok: true, revision: 2, mode: "stable", items: [{ id: "r1", kind: "goal", text: "旧战略规则", source: "manual" }], preferences: {}, ephemeral: false };
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("chat:history")) return { ok: true, turns };
    if (a.endsWith("strategy:get")) return strat;
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h); await sleep(80);
  openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "旧历史消息不会残留");
  // Close bubble
  openBubble(h); await sleep(30);
  // Server clears history & bumps strategy card while closed
  turns = [];
  strat = { ok: true, revision: 3, mode: "active", items: [{ id: "r2", kind: "goal", text: "新战略规则V3", source: "manual" }], preferences: {}, ephemeral: false };
  // Reopen bubble without manual poll
  openBubble(h); await sleep(100);
  excludes(bubble(h).innerHTML, "旧历史消息不会残留");
  bubbleAction(h, "view-steward"); await sleep(60);
  includes(bubble(h).innerHTML, "新战略规则V3");
  h.instance.dispose(); m.shell.remove();

  // Part B: same-seq steady changed=1 followed by full-reload thread:state changed=0 must not lose the persisted suggestion
  const OLD_MS = Date.now() - 3 * 3600_000;
  let seq = 5, seq10Reads = 0;
  const h2 = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) {
      const ch = seq === 10 ? (++seq10Reads === 1 ? 1 : 0) : 0;
      return { protocolVersion: 3, supervising: true, sync: { sequence: seq, state: "idle", changed: ch, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: OLD_MS, tabSuggestion: seq === 10 ? { sequence: seq, text: "新建议" } : null };
    }
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "都做完了", refs: [], primary_action: null }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m2 = h2.mountComposer();
  h2.instance = await mountPlugin(h2); await sleep(80);
  eq(rpcCalls(h2, "analyze").filter((p) => p.automatic).length, 0);
  seq = 10;
  h2.fireWindow("t3-hub-sse-event", { event: "resync" });
  await sleep(800);
  ok(seq10Reads >= 2, "steady poll upgrades to full reload and re-reads thread:state");
  eq(rpcCalls(h2, "analyze").filter((p) => p.automatic).length, 0, "reload stays read-only");
  includes(ghostAt(h2)?.textContent ?? "", "新建议");
  h2.instance.dispose(); m2.shell.remove();
});

test("OptB R3-P0: lost reply after backend auto-starts supervise:start keeps autoArmed fail-closed across remount", async () => {
  let sup = false;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: sup, sessionRevision: 7, authGeneration: 4, pendingL2: null, rounds: 0, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
    if (a.endsWith("supervise:start")) { sup = true; throw new Error("reply_lost_timeout"); }
    if (a.endsWith("supervise:stop")) return { ok: true, supervising: false }; // simulate delayed/ignored backend stop across reload
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: 8, rounds: 1 };
    if (a.endsWith("session:apply")) return sessionAttempt(p);
    return defaultRpc(a, p);
  } });
  h.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h);
  await sleep(120);
  eq(sup, true, "backend started supervising before dropping reply");
  h.instance.dispose();
  h.instance = await mountPlugin(h);
  await sleep(220);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0, "lost-reply auto-start must emit 0 claimL2Attempt after remount");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "reportL2Attempt").length, 0, "lost-reply auto-start must emit 0 reportL2Attempt after remount");
  eq(clicks.send, 0, "lost-reply auto-start must emit 0 send clicks after remount");
  h.instance.dispose(); m.shell.remove();
});

// ---- Opt-B R4: authoritative 3-state supervision + overflow/quota/corrupt fail-closed ----
function makeMemoryStorage({ throwSet = false, allowTombstone = false, throwGet = false, initial = null } = {}) {
  const map = new Map();
  if (initial) for (const [k, v] of Object.entries(initial)) map.set(k, v);
  return {
    _map: map,
    getItem(k) { if (throwGet) throw new Error("SecurityError"); return map.has(k) ? map.get(k) : null; },
    setItem(k, v) {
      if (throwSet && !(allowTombstone && v === '{"o":1}')) throw Object.assign(new Error("QuotaExceededError"), { name: "QuotaExceededError" });
      map.set(k, String(v));
    },
    removeItem(k) { map.delete(k); },
    clear() { map.clear(); },
  };
}

test("OptB R4-1: >128 scope eviction sets autoArmedOverflow=true and blocks L2 on t0 remount", async () => {
  const storage = makeMemoryStorage();
  const activeThreads = new Set();
  const h = createHarness({
    context: { threadId: "t0", environmentId: "local", projectRoot: "/tmp/t0" },
    rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: activeThreads.has(p.threadId), sessionRevision: 7, authGeneration: 4, pendingL2: null, rounds: 0, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
      if (a.endsWith("supervise:start")) { activeThreads.add(p.threadId); return { ok: true, supervising: true, sessionRevision: 7, authGeneration: 4 }; }
      if (a.endsWith("supervise:stop")) return { ok: true, supervising: false };
      if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: 8, rounds: 1 };
      if (a.endsWith("session:apply")) return sessionAttempt(p);
      return defaultRpc(a, p);
    },
  });
  h.ctx.state.threadId = "t0"; h.ctx.state.projectRoot = "/tmp/t0";
  h.ctx.currentThreadId = () => "t0"; h.ctx.routeKey = () => "local/t0";
  h.window.sessionStorage = storage;
  h.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);

  // First mount auto-arms t0, then evict t0 by adding 130 other scopes and persisting.
  h.instance = await mountPlugin(h);
  await sleep(80);
  eq(activeThreads.has("t0"), true, "t0 auto-armed");
  const flags = h.window.__t3HubCompanionScopeFlags;
  ok(flags, "scope flag store must be initialized");
  for (let i = 1; i <= 130; i++) flags.autoArmedScopes.add(`{"threadId":"evict-${i}"}`);
  flags.persist();
  eq(flags.autoArmedOverflow, true, "eviction >128 must set autoArmedOverflow=true");
  ok(!flags.autoArmedScopes.has([...flags.autoArmedScopes].find((s) => s.includes('"t0"')) ?? "__missing__"), "t0 was evicted from bounded set");
  h.instance.dispose();

  // Remount t0 (mock omits supervisionLevel, still reports supervising:true) -> 0 L2!
  delete h.window.__t3HubCompanionScopeFlags; // also verify overflow survives full reload via sessionStorage
  h.instance = await mountPlugin(h);
  await sleep(220);
  eq(h.window.__t3HubCompanionScopeFlags.autoArmedOverflow, true, "autoArmedOverflow must survive reload via sessionStorage");
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0, "must emit 0 claimL2Attempt after >128 eviction");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "reportL2Attempt").length, 0, "must emit 0 reportL2Attempt after >128 eviction");
  eq(clicks.send, 0, "must emit 0 send clicks after >128 eviction");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R4-2: QuotaExceededError tombstone/all-throw, corrupt JSON, and fresh-window supervisionLevel=l1 all block L2", async () => {
  async function runScenario({ storage, initialSup = false, levelOnState, deleteMemoryFlags = false, expectTombstone = false }) {
    let sup = initialSup;
    const h = createHarness({ rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) {
        const base = { ...defaultRpc(a, p), supervising: sup, sessionRevision: 7, authGeneration: 4, pendingL2: null, rounds: 0, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
        if (levelOnState !== undefined) base.supervisionLevel = levelOnState;
        return base;
      }
      if (a.endsWith("supervise:start")) { sup = true; return { ok: true, supervising: true, ...(levelOnState !== undefined ? { supervisionLevel: levelOnState } : {}), sessionRevision: 7, authGeneration: 4 }; }
      if (a.endsWith("supervise:stop")) return { ok: true, supervising: false };
      if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: 8, rounds: 1 };
      if (a.endsWith("session:apply")) return sessionAttempt(p);
      return defaultRpc(a, p);
    } });
    if (storage) h.window.sessionStorage = storage;
    h.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
    const m = h.mountComposer();
    m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text }); m.view.state.doc = makeDoc(tr._text, false); };
    const clicks = { send: 0 };
    const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
    h.instance = await mountPlugin(h);
    await sleep(100);
    if (expectTombstone) eq(storage._map.get("t3.hub.companion.scopeFlags.v1"), '{"o":1}', "QuotaExceededError must write 7-byte tombstone");
    h.instance.dispose();
    if (deleteMemoryFlags) delete h.window.__t3HubCompanionScopeFlags;
    h.instance = await mountPlugin(h);
    await sleep(200);
    excludes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停");
    eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0);
    eq(clicks.send, 0);
    h.instance.dispose(); m.shell.remove();
  }

  // (a) setItem throws QuotaExceededError -> writes 7-byte tombstone '{"o":1}' -> survives full reload
  await runScenario({ storage: makeMemoryStorage({ throwSet: true, allowTombstone: true }), deleteMemoryFlags: true, expectTombstone: true });
  // (b) setItem always throws (even tombstone fails) -> in-memory autoArmedOverflow=true blocks remount
  await runScenario({ storage: makeMemoryStorage({ throwSet: true, allowTombstone: false }), deleteMemoryFlags: false });
  // (c) sessionStorage contains corrupt non-empty JSON -> blocks L2 on mount/remount
  await runScenario({ storage: makeMemoryStorage({ initial: { "t3.hub.companion.scopeFlags.v1": "{corrupt-json" } }), initialSup: true, deleteMemoryFlags: true });
  // (d) sessionStorage.getItem throws -> blocks L2 on mount/remount
  await runScenario({ storage: makeMemoryStorage({ throwGet: true }), initialSup: true, deleteMemoryFlags: true });
  // (e) Fresh window + empty storage + backend reports supervisionLevel:"l1" -> 0 L2 send!
  await runScenario({ storage: makeMemoryStorage(), initialSup: true, levelOnState: "l1", deleteMemoryFlags: true });
});

test("OptB R4-3: config:set rearm keeps level=l1, manual stop->manual start stays L1 across remount, manualStopped blocks auto-start", async () => {
  // Part A: lost reply + config:set rearm must send level:"l1" (never escalate to "l2")
  let supA = false, startCountA = 0;
  const hA = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("config:set")) return { ok: true, config: { ...SETTINGS, ...(p.config || {}), supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: supA, supervisionLevel: supA ? "l1" : "off", sessionRevision: 7, authGeneration: 4, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
    if (a.endsWith("supervise:start")) {
      startCountA++; supA = true;
      if (startCountA === 1) throw new Error("reply_lost");
      return { ok: true, supervising: true, supervisionLevel: p.level || "l1", sessionRevision: 8, authGeneration: 5 };
    }
    return defaultRpc(a, p);
  } });
  hA.instance = await mountPlugin(hA);
  await sleep(80);
  // Reload thread so client sees backend supervising:true supervisionLevel:"l1", then trigger config:set rearm.
  click(hA, "refresh"); await sleep(60);
  change(hA, "Lively", "", false); await sleep(80);
  const rearms = rpcCalls(hA, "supervise:start").slice(1);
  ok(rearms.length >= 1, "config:set must rearm active supervision");
  for (const call of rearms) eq(call.level, "l1", "rearm must never escalate L1 to L2");
  hA.instance.dispose();

  // Part B: manual supervise:stop -> manual supervise:start (without L2) -> remount under global l2=true => 0 L2!
  let supB = false;
  const hB = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: supB, sessionRevision: 7, authGeneration: 4, pendingL2: null, rounds: 0, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
    if (a.endsWith("supervise:start")) { supB = true; return { ok: true, supervising: true, sessionRevision: 8, authGeneration: 5 }; }
    if (a.endsWith("supervise:stop")) { supB = false; return { ok: true, supervising: false, sessionRevision: 9, authGeneration: 6 }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: 10, rounds: 1 };
    if (a.endsWith("session:apply")) return sessionAttempt(p);
    return defaultRpc(a, p);
  } });
  hB.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const mB = hB.mountComposer();
  mB.view.dispatch = (tr) => { mB.calls.dispatch.push({ text: tr._text }); mB.view.state.doc = makeDoc(tr._text, false); };
  const clicksB = { send: 0 };
  const sendBtnB = hB.document.createElement("button"); sendBtnB.setAttribute("aria-label", "发送消息"); sendBtnB.click = () => clicksB.send++; mB.shell.appendChild(sendBtnB);
  hB.instance = await mountPlugin(hB); await sleep(80);
  click(hB, "supervise-stop"); await sleep(60);
  click(hB, "supervise-start"); await sleep(60);
  const manualStart = rpcCalls(hB, "supervise:start").at(-1);
  eq(manualStart.level, "l1", "manual supervise:start must default to level=l1");
  hB.instance.dispose();
  // Remount with backend still reporting supervising:true (simulate delayed stop) -> must stay L1, 0 L2!
  supB = true;
  hB.instance = await mountPlugin(hB); await sleep(200);
  excludes(bubble(hB).innerHTML, "后自动发送给主 AI", "立即暂停");
  eq(rpcCalls(hB, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0);
  eq(clicksB.send, 0);
  hB.instance.dispose(); mB.shell.remove();

  // Part C: thread:state returning manualStopped:true blocks maybeAutoSupervise completely
  const hC = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, supervisionLevel: "off", manualStopped: true };
    return defaultRpc(a, p);
  } });
  hC.instance = await mountPlugin(hC); await sleep(100);
  eq(rpcCalls(hC, "supervise:start").length, 0, "manualStopped=true from server must prevent maybeAutoSupervise");
  hC.instance.dispose();
});

test("OptB R4-4: explicit setAutopilot(true) after >128 overflow and quota error upgrades to level=l2, completes L2 send, and dispose preserves L2", async () => {
  const storage = makeMemoryStorage({ throwSet: true, allowTombstone: true });
  let sup = false, level = "off", rev = 7, auth = 4, seq = 10, l2Enabled = true, pendingL2 = null, rounds = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: l2Enabled, maxRounds: 5 } } };
    if (a.endsWith("config:set")) {
      if (p.config?.supervision?.l2AutoSendExperimental !== undefined) l2Enabled = p.config.supervision.l2AutoSendExperimental;
      return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: l2Enabled, maxRounds: 5 } } };
    }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: sup, supervisionLevel: level, manualStopped: false, sessionRevision: rev, authGeneration: auth, pendingL2, rounds, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now() - 10_000 };
    if (a.endsWith("supervise:start")) {
      const nextLevel = p.level || "l1";
      if (level !== nextLevel) { level = nextLevel; rev++; auth++; }
      sup = true;
      return { ok: true, supervising: true, supervisionLevel: level, manualStopped: false, sessionRevision: rev, authGeneration: auth };
    }
    if (a.endsWith("supervise:stop")) {
      if (p.level === "l1" && level === "l2") return { ok: true, supervising: true, supervisionLevel: "l2", manualStopped: false, sessionRevision: rev, authGeneration: auth };
      sup = false; level = "off"; rev++; auth++;
      return { ok: true, supervising: false, supervisionLevel: "off", manualStopped: !p.auto, sessionRevision: rev, authGeneration: auth };
    }
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: level === "l2" ? FILL_TEMPLATE : null, revision: 3, sessionRevision: rev, rounds };
    if (a.endsWith("session:apply")) {
      if (p.op === "claimL2Attempt") {
        if (level !== "l2" || p.authGeneration !== auth) return { ok: false, code: "INVALID_PARAMS" };
        pendingL2 = { attemptId: p.attemptId, sourceSequence: p.sourceSequence, draftDigest: p.draftDigest, state: "claimed" };
        rev++; return { ok: true, sessionRevision: rev, pendingL2, rounds };
      }
      if (p.op === "reportL2Attempt") {
        if (pendingL2) pendingL2.state = p.state;
        if (p.state === "confirmed") rounds++;
        rev++; return { ok: true, sessionRevision: rev, pendingL2, rounds };
      }
    }
    return defaultRpc(a, p);
  } });
  h.window.sessionStorage = storage;
  h.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);

  // First mount auto-arms L1 and hits both >128 overflow and QuotaExceededError.
  h.instance = await mountPlugin(h);
  await sleep(100);
  const flags = h.window.__t3HubCompanionScopeFlags;
  for (let i = 1; i <= 130; i++) flags.autoArmedScopes.add(`{"threadId":"ovf-${i}"}`);
  flags.persist();
  eq(flags.autoArmedOverflow, true);
  h.instance.dispose();

  // Remount: L1 is blocked from inheriting L2.
  h.instance = await mountPlugin(h);
  await sleep(140);
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0);
  eq(clicks.send, 0);

  // User explicitly enables autopilot via settings checkbox, then next turn arrives!
  const settingsEl = pane(h, true);
  const checkbox = settingsEl.querySelector('[name="companionL2Experimental"]');
  ok(checkbox);
  checkbox.focus(); checkbox.checked = true;
  eq(h.actions.change({ target: checkbox }), true);
  await sleep(100);
  seq = 11;
  click(h, "refresh");
  await sleep(260);

  ok(rpcCalls(h, "supervise:start").some((p) => p.level === "l2"), "explicit setAutopilot(true) must send supervise:start { level: 'l2' }");
  eq(level, "l2");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 1, "explicit L2 must claim once");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "reportL2Attempt").length, 1, "explicit L2 must report once");
  eq(clicks.send, 1, "explicit L2 must complete send once");

  // Dispose must NOT send supervise:stop to kill explicit L2!
  const stopsBeforeDispose = rpcCalls(h, "supervise:stop").length;
  h.instance.dispose();
  await sleep(60);
  eq(rpcCalls(h, "supervise:stop").length, stopsBeforeDispose, "dispose must emit 0 supervise:stop for explicit L2");
  eq(level, "l2", "backend explicit L2 must remain armed across dispose");
  m.shell.remove();
});

test("OptB R4-5: stale Window A cached L2 saving livelyMotion sends auto l1 rearm, respects Window B manualStopped with 0 toast and 0 L2 send", async () => {
  // Backend mirrors Window B manually stopping while Window A still caches supervisionLevel:"l2".
  let backendSupervising = true, backendLevel = "l2", backendManualStopped = false, rev = 7, auth = 4, seq = 10;
  let lively = true;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, livelyMotion: lively, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("config:set")) {
      if (typeof p.config?.livelyMotion === "boolean") lively = p.config.livelyMotion;
      return { ok: true, config: { ...SETTINGS, livelyMotion: lively, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    }
    if (a.endsWith("thread:state")) {
      return {
        ...defaultRpc(a, p),
        supervising: backendSupervising, supervisionLevel: backendLevel, manualStopped: backendManualStopped,
        sessionRevision: rev, authGeneration: auth, pendingL2: null, rounds: 0,
        sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 10, lastMessageAtMs: Date.now() - 10_000,
      };
    }
    if (a.endsWith("supervise:start")) {
      const reqLevel = p.level || "l1", isAuto = p.auto === true;
      if (reqLevel === "l2" && isAuto) return { ok: false, code: "INVALID_PARAMS" };
      if (isAuto && backendManualStopped) {
        return { ok: true, supervising: false, supervisionLevel: "off", manualStopped: true, sessionRevision: rev, authGeneration: auth };
      }
      backendSupervising = true; backendLevel = reqLevel;
      if (!isAuto) backendManualStopped = false;
      rev++; auth++;
      return { ok: true, supervising: true, supervisionLevel: backendLevel, manualStopped: backendManualStopped, sessionRevision: rev, authGeneration: auth };
    }
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: backendLevel === "l2" ? FILL_TEMPLATE : null, revision: 3, sessionRevision: rev, rounds: 0 };
    if (a.endsWith("session:apply")) return sessionAttempt(p);
    return defaultRpc(a, p);
  } });
  h.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);

  // Window A mounts and caches live L2 from initial thread:state.
  h.instance = await mountPlugin(h);
  await sleep(60);
  // Window B manually stops supervision on backend before Window A saves an unrelated setting.
  backendSupervising = false; backendLevel = "off"; backendManualStopped = true; rev = 8; auth = 5;

  const startMark = rpcCalls(h, "supervise:start").length;
  const toastMark = h.toasts.length;
  change(h, "Lively", "", false);
  await sleep(100);

  const rearmCalls = rpcCalls(h, "supervise:start").slice(startMark);
  eq(rearmCalls.length, 1, "saveSettings must send exactly 1 rearm supervise:start");
  eq(rearmCalls[0].level, "l1", "saveSettings rearm must send level='l1', never 'l2'");
  eq(rearmCalls[0].auto, true, "saveSettings rearm must send auto=true");
  eq(backendSupervising, false, "backend must remain stopped (Window B manual stop preserved)");
  eq(backendLevel, "off", "backend supervisionLevel must remain 'off'");
  eq(backendManualStopped, true, "backend manualStopped must remain true");
  eq(h.toasts.length, toastMark, "manualStopped rearm decline must emit 0 error toasts");
  const settingsHtml = pane(h, true).innerHTML;
  excludes(settingsHtml, "supervision_restore_failed");
  eq(pane(h, true).querySelector('[name="companionL2Experimental"]')?.checked, false, "local L2 UI must sync off after manualStopped");

  // Even when a new turn seq=11 arrives on Window A, manualStopped=true keeps 0 extra supervise:start and 0 L2 send.
  seq = 11;
  click(h, "refresh");
  await sleep(160);
  eq(rpcCalls(h, "supervise:start").slice(startMark).length, 1, "local manualStopped=true must prevent subsequent maybeAutoSupervise");
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "t3-comp-l2-bar");
  eq(rpcCalls(h, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0, "must emit 0 claimL2Attempt");
  eq(clicks.send, 0, "must emit 0 send clicks");
  h.instance.dispose(); m.shell.remove();
});

test("OptB R4-6: manual supervise:stop queued behind slow session:apply still delivers after immediate thread switch", async t => {
  let backendSupervising = false, backendLevel = "off", backendManualStopped = false, rev = 7, auth = 4, seq = 10, syncState = "idle";
  let globalL2 = false;
  const slowModel = deferred();
  const sharedRpc = async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: globalL2, maxRounds: 5 } } };
    if (a.endsWith("config:set")) {
      if (typeof p.config?.supervision?.l2AutoSendExperimental === "boolean") globalL2 = p.config.supervision.l2AutoSendExperimental;
      return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: globalL2, maxRounds: 5 } } };
    }
    if (a.endsWith("status")) return { ...defaultRpc(a, p), protocolVersion: 3, schemaVersion: 3 };
    if (a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), protocolVersion: 3, supervising: backendSupervising, supervisionLevel: backendLevel, manualStopped: backendManualStopped, sessionRevision: rev, authGeneration: auth, pendingL2: null, rounds: 0, sync: { sequence: seq, state: syncState, changed: seq > 10 ? 1 : 0, blocked: 0 }, analyzedThrough: 10, lastMessageAtMs: Date.now() - 10_000 };
    }
    if (a.endsWith("supervise:start")) {
      if (p.threadId === "t1") {
        const reqLvl = p.level === "l2" ? "l2" : "l1";
        if (!(p.auto === true && backendManualStopped)) {
          if (backendLevel !== reqLvl) { rev++; auth++; }
          backendSupervising = true; backendLevel = reqLvl;
          if (p.auto !== true) backendManualStopped = false;
        }
      }
      return { ok: true, supervising: backendSupervising, supervisionLevel: backendLevel, manualStopped: backendManualStopped, sessionRevision: rev, authGeneration: auth };
    }
    if (a.endsWith("supervise:stop")) {
      if (p.threadId === "t1") {
        if (!(p.level === "l1" && backendLevel === "l2")) {
          if (backendLevel !== "off") { rev++; auth++; }
          backendSupervising = false; backendLevel = "off";
          if (p.auto !== true) backendManualStopped = true;
        }
      }
      return { ok: true, supervising: backendSupervising, supervisionLevel: backendLevel, manualStopped: backendManualStopped, sessionRevision: rev, authGeneration: auth };
    }
    if (a.endsWith("session:apply") && p.op === "setModelOverride") {
      await slowModel.promise;
      rev++;
      return { ok: true, sessionRevision: rev, authGeneration: auth, modelOverride: p.modelOverride ?? null };
    }
    if (a.endsWith(":analyze")) return { ok: true, analysis: v3Execution, executionDraft: FILL_TEMPLATE, revision: 3, sessionRevision: rev, rounds: 1 };
    if (a.endsWith("session:apply")) return sessionAttempt(p);
    return defaultRpc(a, p);
  };
  const hA = createHarness({ rpcHandler: sharedRpc });
  t.after(() => { slowModel.resolve(); hA.instance?.dispose(); });
  hA.mountComposer();
  hA.instance = await mountPlugin(hA);
  await sleep(80);
  eq(backendLevel, "l1", "initial auto-arm starts L1");

  // Explicitly promote to L2 via Settings L2 toggle.
  const l2Toggle = pane(hA, true).querySelector('[name="companionL2Experimental"]');
  ok(l2Toggle, "L2 toggle rendered");
  l2Toggle.focus(); l2Toggle.checked = true;
  eq(hA.actions.change({ target: l2Toggle }), true);
  await sleep(100);
  eq(backendLevel, "l2", "explicit toggle upgrades backend to L2");

  // Enqueue slow setModelOverride, then click manual Stop, then immediately switch to t2.
  openBubble(hA); await sleep(40);
  eq(bubble(hA).querySelector('[data-bubble-setting="modelOverride"]'), null);
  click(hA, "supervise-stop");
  await sleep(10);
  local(hA, "t2");
  await sleep(20);
  slowModel.resolve();
  await sleep(120);

  const manualStops = rpcCalls(hA, "supervise:stop").filter((p) => p.threadId === "t1" && p.auto !== true);
  eq(manualStops.length, 1, "manual supervise:stop must still reach backend even after immediate thread switch");
  eq(backendSupervising, false, "backend must be stopped");
  eq(backendLevel, "off", "backend supervisionLevel must be off");
  eq(backendManualStopped, true, "backend manualStopped must be true");

  // Window B opens t1 on next turn -> must stay stopped with 0 L2 send.
  seq = 11; syncState = "candidate_done";
  const hB = createHarness({ rpcHandler: sharedRpc });
  t.after(() => hB.instance?.dispose());
  hB.ctx.later = (fn, delay) => setTimeout(fn, delay === 1000 ? 20 : delay);
  const mB = hB.mountComposer();
  mB.view.dispatch = (tr) => { mB.calls.dispatch.push({ text: tr._text }); mB.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = hB.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; mB.shell.appendChild(sendBtn);
  hB.instance = await mountPlugin(hB);
  await sleep(180);
  eq(rpcCalls(hB, "session:apply").filter((p) => p.op === "claimL2Attempt").length, 0, "Window B must emit 0 claimL2Attempt");
  eq(clicks.send, 0, "Window B must emit 0 send clicks");
  hB.instance.dispose(); mB.shell.remove();
});

test("OptB R4-7: closing bystander Window B never stops Window A's active L1 when global L2=true", async t => {
  let backendSupervising = false, backendLevel = "off";
  const sharedRpc = async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: backendSupervising, supervisionLevel: backendLevel, manualStopped: false, sessionRevision: 7, authGeneration: 4 };
    }
    if (a.endsWith("supervise:start")) {
      backendSupervising = true; backendLevel = p.level === "l2" ? "l2" : "l1";
      return { ok: true, supervising: true, supervisionLevel: backendLevel, manualStopped: false, sessionRevision: 8, authGeneration: 4 };
    }
    if (a.endsWith("supervise:stop")) {
      backendSupervising = false; backendLevel = "off";
      return { ok: true, supervising: false, supervisionLevel: "off", manualStopped: p.auto !== true, sessionRevision: 9, authGeneration: 5 };
    }
    return defaultRpc(a, p);
  };
  const hA = createHarness({ rpcHandler: sharedRpc });
  const hB = createHarness({ rpcHandler: sharedRpc });
  t.after(() => { hA.instance?.dispose(); hB.instance?.dispose(); });

  hA.instance = await mountPlugin(hA);
  await sleep(80);
  eq(backendSupervising, true, "Window A auto-arms L1");
  eq(backendLevel, "l1");

  hB.instance = await mountPlugin(hB);
  await sleep(80);
  eq(rpcCalls(hB, "supervise:start").length, 0, "bystander Window B observes existing L1 without starting");
  hB.instance.dispose();
  await sleep(60);
  eq(rpcCalls(hB, "supervise:stop").length, 0, "closing bystander Window B must emit 0 supervise:stop");
  eq(backendSupervising, true, "Window A's L1 supervision must remain active");
  eq(backendLevel, "l1", "backend must stay at l1");
});

test("OptB R4-8: repeated hot reload + thread switch under default L2=false preserves auto-slot ownership (peak active <= 1 across 66 cycles)", async t => {
  const active = new Set();
  let peak = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: false, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) {
      if (!active.has(p.threadId) && active.size >= 64) return { ok: false, code: "COMPANION_UNAVAILABLE", error: "queue_cap" };
      const sup = active.has(p.threadId);
      return { ...defaultRpc(a, p), supervising: sup, supervisionLevel: sup ? "l1" : "off", manualStopped: false };
    }
    if (a.endsWith("supervise:start")) {
      if (!active.has(p.threadId) && active.size >= 64) return { ok: false, code: "COMPANION_UNAVAILABLE", error: "queue_cap" };
      active.add(p.threadId);
      peak = Math.max(peak, active.size);
      return { ok: true, supervising: true, supervisionLevel: "l1", manualStopped: false };
    }
    if (a.endsWith("supervise:stop")) {
      active.delete(p.threadId);
      return { ok: true, supervising: false, supervisionLevel: "off", manualStopped: false };
    }
    return defaultRpc(a, p);
  } });
  t.after(() => h.instance?.dispose());

  h.instance = await mountPlugin(h);
  await flushRpc();
  eq(active.has("t1"), true, "initial t1 auto-armed");
  for (let i = 1; i <= 66; i++) {
    h.instance.dispose();
    await flushRpc();
    h.instance = await mountPlugin(h);
    await flushRpc();
    local(h, `t-reload-${i}`);
    await flushRpc();
  }
  ok(peak <= 2, `peak active slots across 66 hot-reload+switch cycles must stay bounded (got ${peak})`);
  eq(active.size, 1, "only the current thread slot should remain active");
  eq(active.has("t-reload-66"), true, "66th thread must load and auto-arm without hitting 64-slot cap");
});

// Warm suggestions arrive on thread:state. No prediction request, polling loop or automatic L1 analysis.
test("FastTab-1: idle manualStopped thread consumes a persisted suggestion without an RPC or toast", async t => {
  const p = await ft9Mount(t, { generation: 4, persisted: true });
  includes(p.ghost()?.textContent ?? "", p.tab.text);
  await p.client.loadThread();
  eq(rpcCalls(p.h, "tab:predict").length, 0); eq(rpcCalls(p.h, "analyze").length, 0);
  eq(p.h.toasts.length, 0);
});

test("FastTab-2: a late read after switching threads cannot replace the new thread's suggestion", async t => {
  const gate = deferred();
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (!a.endsWith("thread:state")) return defaultRpc(a, p);
    if (p.threadId === "t1") await gate.promise;
    return { ...defaultRpc(a, p), manualStopped: true, tabSuggestion: { sequence: 5, text: "建议-" + p.threadId } };
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  local(h, "t2"); await flushRpc(); gate.resolve(); await flushRpc();
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "建议-t2");
  local(h, "t1"); await flushRpc();
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "建议-t1");
  eq(rpcCalls(h, "tab:predict").length + rpcCalls(h, "analyze").length, 0);
});

test("FastTab-3: persisted tabSuggestion is restored in the same read, with no warm-up request", async t => {
  const st = { persisted: false }, p = await ft9Mount(t, st);
  eq(p.ghost(), null); st.persisted = true;
  await p.client.loadThread({ steady: true });
  includes(p.ghost()?.textContent ?? "", p.tab.text);
  eq(rpcCalls(p.h, "tab:predict").length + rpcCalls(p.h, "analyze").length, 0);
});

test("FastTab-4: muted, waiting_user, running, non-empty composer, Esc dismissed, and L2 autopilot emit 0 tab:predict", async t => {
  const cases = [
    { name: "muted", ts: { muted: true, sync: { sequence: 5, state: "idle", changed: 0, blocked: 0 } } },
    { name: "waiting_user", ts: { muted: false, sync: { sequence: 5, state: "waiting_user", changed: 0, blocked: 0 } } },
    { name: "running", ts: { muted: false, sync: { sequence: 5, state: "running", changed: 0, blocked: 0 } } },
    { name: "non-empty", ts: { muted: false, sync: { sequence: 5, state: "idle", changed: 0, blocked: 0 } }, editorOpts: { text: "我已经写了一半" } },
    { name: "l2-autopilot", cfg: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } }, ts: { muted: false, supervising: true, supervisionLevel: "l2", manualStopped: false, sync: { sequence: 5, state: "idle", changed: 0, blocked: 0 } } },
  ];
  for (const c of cases) {
    const h = createHarness({ rpcHandler: async (a, p) => {
      if (a.endsWith("config:get") && c.cfg) return { ok: true, config: c.cfg };
      if (a.endsWith("thread:state")) {
        return {
          ...defaultRpc(a, p), protocolVersion: 3, supervising: false, supervisionLevel: "off", manualStopped: true,
          analyzedThrough: 5, tabSuggestion: { sequence: 5, text: "不应显示" }, ...c.ts,
        };
      }
      if (a === "companion:tab:predict") return { ok: true, tabSuggestion: { sequence: 5, text: "不应触发" } };
      return defaultRpc(a, p);
    } });
    const m = h.mountComposer(c.editorOpts ? { editorOpts: c.editorOpts } : {});
    h.instance = await mountPlugin(h);
    await flushRpc();
    eq(h.document.getElementById("t3-hud-prompt-ghost"), null, c.name + " must block restore");
    eq(rpcCalls(h, "tab:predict").length, 0, `${c.name} must emit 0 companion:tab:predict`);
    h.instance.dispose(); m.shell.remove();
  }
  // Esc dismissed case
  let tabSug = { sequence: 5, text: "先显示再Esc退订" };
  const hEsc = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) {
      return {
        ...defaultRpc(a, p), protocolVersion: 3, supervising: false, supervisionLevel: "off", manualStopped: true,
        muted: false, sync: { sequence: 5, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 5, tabSuggestion: tabSug,
      };
    }
    if (a === "companion:tab:predict") return { ok: true, tabSuggestion: { sequence: 5, text: "退订后绝不复活" } };
    return defaultRpc(a, p);
  } });
  const mEsc = hEsc.mountComposer();
  t.after(() => { hEsc.instance?.dispose(); mEsc.shell.remove(); });
  hEsc.instance = await mountPlugin(hEsc);
  await sleep(60);
  ok(hEsc.document.getElementById("t3-hud-prompt-ghost"), "initial tabSuggestion shown before Esc");
  mEsc.editorEl.dispatch("keydown", { key: "Escape", target: mEsc.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  await sleep(40);
  tabSug = null;
  click(hEsc, "refresh");
  await sleep(220);
  eq(rpcCalls(hEsc, "tab:predict").length, 0, "Esc-dismissed sequence must emit 0 companion:tab:predict");
});

for (const [name, lastMessageAtMs, persisted] of [
  ["FastTab-5: fresh candidate", Date.now(), false], ["FastTab-6: wake with a live suggestion", Date.now() - 3600_000, true],
  ["FastTab-9: repeated cold reads", Date.now() - 3600_000, false],
]) test(name + " leaves prediction and retries to the daemon", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...candidate(10), protocolVersion: 3, supervisionLevel: "l1", analyzedThrough: 0,
      lastMessageAtMs, tabSuggestion: persisted ? { sequence: 10, text: "落盘建议" } : null };
    if (a.endsWith(":analyze") || a.endsWith("tab:predict")) return { ok: false, code: "DEADLINE_EXCEEDED" };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  for (const fn of h.eventHandlers.visible || []) fn();
  for (let i = 0; i < 4; i++) { click(h, "refresh"); await flushRpc(); }
  eq(Boolean(h.document.getElementById("t3-hud-prompt-ghost")), persisted);
  eq(rpcCalls(h, "tab:predict").length + rpcCalls(h, "analyze").length, 0);
});

test("FastTab-7: late V3 status restores a persisted suggestion with no model calls", async t => {
  const gate = deferred();
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:status") return gate.promise;
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), manualStopped: true, tabSuggestion: { sequence: 5, text: "晚到协议" } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  gate.resolve(defaultRpc("companion:status")); await flushRpc();
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "晚到协议");
  eq(rpcCalls(h, "tab:predict").length + rpcCalls(h, "analyze").length, 0);
});

test("FastTab-8: running, protocol downgrade, generation change and backend L2 block late snapshot ghosts", async t => {
  for (const signal of ["running", "downgrade", "generation"]) {
    const st = { generation: 4, persisted: false }, p = await ft9Mount(t, st);
    st.persisted = true; p.tab.gate = deferred();
    const read = p.client.loadThread(); await flushRpc();
    eq(p.tab.calls, 1);
    if (signal === "running") p.h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning: true } });
    if (signal === "downgrade") { st.statusProto = 2; await p.client.loadModelsAndStatus(); }
    if (signal === "generation") { openBubble(p.h); bubbleAction(p.h, "chat-clear"); await flushRpc(); eq(p.client.state.threadState.generation, 5); }
    p.tab.gate.resolve(); await read; p.assertTabBlocked(signal);
    eq(rpcCalls(p.h, "tab:predict").length, 0);
    if (signal === "running") p.h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning: false } });
    if (signal === "downgrade") { st.statusProto = 3; await p.client.loadModelsAndStatus(); }
    st.persisted = true; await p.client.loadThread(); ok(p.ghost(), "a valid fresh snapshot works after " + signal);
  }
  // 4: switching to a thread with backend supervisionLevel=l2 (cross-thread isAutopilotEffective=false) blocks both tab:predict and restoreTabSuggestion
  {
    let t2TabCalls = 0;
    const h = createHarness({ rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) {
        if (p.threadId === "t2") {
          return {
            ...defaultRpc(a, p), protocolVersion: 3, supervising: true, supervisionLevel: "l2", manualStopped: false,
            muted: false, sync: { sequence: 33, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 33,
            tabSuggestion: { sequence: 33, text: "L2会话不应弹出的灰字" },
          };
        }
        return {
          ...defaultRpc(a, p), protocolVersion: 3, supervising: false, supervisionLevel: "off", manualStopped: true,
          muted: false, sync: { sequence: 33, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 33, tabSuggestion: null,
        };
      }
      if (a === "companion:tab:predict") {
        if (p.threadId === "t2") t2TabCalls++;
        return { ok: true, tabSuggestion: null, skipped: "mock" };
      }
      return defaultRpc(a, p);
    } });
    const m = h.mountComposer();
    t.after(() => { h.instance?.dispose(); m.shell.remove(); });
    h.instance = await mountPlugin(h);
    await sleep(60);
    // Switch to t2 where backend explicitly says supervisionLevel="l2" (even though cross-thread autopilot is not locally armed)
    local(h, "t2");
    await sleep(240);
    eq(t2TabCalls, 0, "backend supervisionLevel=l2 thread must emit 0 companion:tab:predict");
    eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "backend supervisionLevel=l2 thread must NOT restore tabSuggestion as ghost");
  }
});

async function ft9Mount(t, st) {
  const source = uiSource.replace(/\bdispose:\s*disposePlugin\b/, "$&,client,flow,ghostCtrl");
  const tab = { calls: 0, gate: null, text: "清聊前旧灰字FT9" };
  const h = makeHarness(dom, sandbox => vm.runInNewContext(source, Object.assign(sandbox, { crypto: require("node:crypto").webcrypto, TextEncoder }), { filename: "ui.js" }), {
    rpcHandler: async (a, p) => {
      if (a === "companion:status") {
        if (st.statusFail) return { ok: false, code: "COMPANION_UNAVAILABLE", error: "status_down" };
        return { ...defaultRpc(a, p), protocolVersion: st.statusProto ?? 3 };
      }
      if (a.endsWith("thread:state")) {
        const snapshot = {
          ...defaultRpc(a, p), protocolVersion: st.proto ?? 3, supervising: st.level === "l2", supervisionLevel: st.level ?? "off",
          manualStopped: st.level !== "l2", muted: false, generation: st.generation ?? 4,
          sync: { sequence: 40, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 40,
          tabSuggestion: (st.persisted ?? st.generation === 4) ? { sequence: 40, text: tab.text } : null,
        };
        if (tab.gate) { tab.calls++; await tab.gate.promise; }
        return snapshot;
      }
      if (a.endsWith("chat:history")) return { ok: true, turns: W7B_T1_TURNS, total: W7B_T1_TURNS.length };
      if (a.endsWith("chat:clear")) { st.generation = (st.generation ?? 4) + 1; st.persisted = false; return { ok: true, cleared: 2 }; }
      return defaultRpc(a, p);
    },
  });
  const m = h.mountComposer();
  const instance = await mountPlugin(h);
  h.instance = instance;
  t.after(() => { instance.dispose(); m.shell.remove(); });
  const ghost = () => h.document.getElementById("t3-hud-prompt-ghost");
  const writes = () => m.calls.dispatch.map(x => x.text);
  const assertTabBlocked = (label) => {
    const before = writes().length;
    pressTab(m);
    eq(writes().length, before, label + ": Tab must write nothing");
    eq(ghost(), null, label + ": stale ghost must be cleared");
  };
  return { h, m, tab, ghost, writes, client: instance.client, assertTabBlocked };
}

const FT10_CASES = {
  "1 taskRuntime.isRunning=true": async (p) => { p.h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning: true } }); },
  "2 same-sequence generation 4->5": async (p, st) => { st.generation = 5; await p.client.loadThread(); },
  "3a thread protocol 3->2": async (p, st) => { st.proto = 2; await p.client.loadThread(); },
  "3b thread protocol 3->0": async (p, st) => { st.proto = 0; await p.client.loadThread(); },
  "3c status protocol reports 0": async (p, st) => { st.statusProto = 0; await p.client.loadModelsAndStatus(); await sleep(10); },
  "3d status refresh fails": async (p, st) => { st.statusFail = true; await p.client.loadModelsAndStatus(); await sleep(10); },
  "4 same thread enters supervisionLevel=l2": async (p, st) => { st.level = "l2"; await p.client.loadThread(); },
  "5 real chat:clear then host visible before next thread:state": async (p) => {
    openBubble(p.h); await sleep(80);
    bubbleAction(p.h, "chat-clear"); await sleep(80);
    eq(rpcCalls(p.h, "chat:clear").length, 1, "chat:clear sent");
    for (const fn of p.h.eventHandlers.visible || []) fn();
  },
};
for (const [name, mutate] of Object.entries(FT10_CASES)) {
  test("FastTab-10 (R3 P1-5) path " + name + ": visible fast-tab ghost is revoked and Tab writes nothing", async t => {
    const st = { generation: 4, proto: 3, level: "off" };
    const p = await ft9Mount(t, st);
    await sleep(240);
    ok(p.ghost(), "ghost must be visible before the state change");
    includes(p.ghost().textContent, p.tab.text);
    await mutate(p, st);
    p.assertTabBlocked("path " + name);
    if (name.startsWith("5 ")) {
      eq(p.client.state.threadState.tabSuggestion, null, "cleared chat drops the local tabSuggestion");
      eq(p.client.state.threadState.generation, 5, "cleared chat advances the local generation");
    }
  });
}

test("FastTab-10 (R3 P1-5) path 6 real chat:clear succeeds while pre-clear thread:state is in flight: late reply is dropped", async t => {
  const st = { generation: 4, proto: 3, level: "off", persisted: false };
  const p = await ft9Mount(t, st);
  openBubble(p.h); await flushRpc();
  st.persisted = true; p.tab.gate = deferred();
  const read = p.client.loadThread(); await flushRpc();
  eq(p.tab.calls, 1, "pre-clear thread:state in flight"); eq(p.ghost(), null);
  bubbleAction(p.h, "chat-clear"); await sleep(80);
  eq(rpcCalls(p.h, "chat:clear").length, 1, "chat:clear sent");
  p.tab.gate.resolve(); await read;
  eq(p.client.state.threadState.generation, 5); eq(p.client.state.threadState.tabSuggestion, null);
  p.assertTabBlocked("path 6 late thread:state after chat:clear");
  eq(rpcCalls(p.h, "tab:predict").length, 0);
});

for (const [label, applyState] of [
  ["enters supervisionLevel=l2", (st) => { st.level = "l2"; }],
  ["becomes muted", (st) => { st.muted = true; }],
  ["advances sequence 40->41", (st) => { st.seq = 41; }],
  ["downgrades protocol to V2", (st) => { st.proto = 2; }],
]) {
  test("FastTab-11 (R4 P1-5): out-of-order thread:state(gen 5) before chat:clear reply must NOT bump generation to 6 or drop " + label, async t => {
    const clearGate = deferred();
    const st = { generation: 4, proto: 3, level: "off", muted: false, seq: 40, persistedSeq: 0 };
    const source = uiSource.replace(/\bdispose:\s*disposePlugin\b/, "$&,client,flow,ghostCtrl");
    let tabCalls = 0;
    const h = makeHarness(dom, sandbox => vm.runInNewContext(source, Object.assign(sandbox, { crypto: require("node:crypto").webcrypto, TextEncoder }), { filename: "ui.js" }), {
      rpcHandler: async (a, p) => {
        if (a === "companion:status") return { ...defaultRpc(a, p), protocolVersion: 3 };
        if (a.endsWith("thread:state")) {
          return {
            ...defaultRpc(a, p), protocolVersion: st.proto, supervising: st.level === "l2", supervisionLevel: st.level,
            manualStopped: st.level !== "l2", muted: st.muted, generation: st.generation,
            sync: { sequence: st.seq, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: st.seq,
            tabSuggestion: st.persistedSeq ? { sequence: st.persistedSeq, text: "清聊后五代建议FT11" } : null,
          };
        }
        if (a === "companion:tab:predict") {
          tabCalls++;
          if (st.generation === 5 && tabCalls === 1) return { ok: true, tabSuggestion: { sequence: st.seq, text: "清聊后五代建议FT11" } };
          return { ok: true, tabSuggestion: null, skipped: "mock" };
        }
        if (a.endsWith("chat:history")) return { ok: true, turns: W7B_T1_TURNS, total: W7B_T1_TURNS.length };
        if (a.endsWith("chat:clear")) {
          // Server commits gen 4 -> 5 immediately, then reply is delayed until after thread:state(gen 5) arrives.
          st.generation = 5;
          st.persistedSeq = 0;
          await clearGate.promise;
          return { ok: true, cleared: 2 };
        }
        return defaultRpc(a, p);
      },
    });
    const m = h.mountComposer();
    const instance = await mountPlugin(h);
    h.instance = instance;
    t.after(() => { instance.dispose(); m.shell.remove(); });
    eq(instance.client.state.threadState.generation, 4, "initial generation is 4");
    openBubble(h); await sleep(60);
    bubbleAction(h, "chat-clear"); await sleep(40);
    eq(rpcCalls(h, "chat:clear").length, 1, "chat:clear dispatched and in flight");
    // Out-of-order refresh arrives with server's authoritative generation 5 before chat:clear reply returns.
    st.persistedSeq = 40;
    await instance.client.loadThread();
    eq(instance.client.state.threadState.generation, 5, "refresh advances client to generation 5");
    ok(h.document.getElementById("t3-hud-prompt-ghost"), "gen-5 suggestion is visible");
    // Now delayed chat:clear reply arrives without explicit generation field.
    clearGate.resolve(); await sleep(50);
    eq(instance.client.state.threadState.generation, 5, "chat:clear reply must NOT double-increment generation 5->6");
    // Subsequent authoritative gen-5 state change must be accepted and revoke the gen-5 ghost.
    applyState(st);
    await instance.client.loadThread();
    await instance.client.loadThread();
    const before = m.calls.dispatch.length;
    pressTab(m);
    eq(m.calls.dispatch.length, before, label + ": Tab must write nothing after gen-5 state update");
    eq(h.document.getElementById("t3-hud-prompt-ghost"), null, label + ": ghost must be cleared");
  });
}

// ---- Wave 5B: structured bubble prose, arrow fill, draft cards, option cards, quick bar, bot skills ----
const W5B_WALL = "结论：这一步可以先小步快跑推进，风险可控但要盯紧验收。一是先把需求边界写成三条不可触碰的红线，二是把架构改动限制在一个文件里，三是跑完回归再交出草稿。风险：直接改全局配置可能影响其他会话。建议：先在独立链路验证。拍板选项：选项一：先做最小改动并跑回归；选项二：先暂停改需求再整体重排；推荐选一。";
const W5B_HISTORY_TURNS = [
  { id: 1, role: "user", text: "第一问", createdAtMs: 1700000000000 },
  { id: 2, role: "assistant", text: "建议A正文", draftPrompt: "【大白话目标（可直接改）】把报表导出来\n【给执行 AI 的技术明细】SELECT 明细ABC", createdAtMs: 1700000060000 },
  { id: 3, role: "user", text: "第二问", createdAtMs: 1700000120000 },
  { id: 4, role: "assistant", text: "第二条普通回复正文", draftPrompt: null, createdAtMs: 1700000180000 },
];
const W5B_OPTION_TURNS = [
  { id: 1, role: "user", text: "给我两个拍板选项", createdAtMs: 1700000000000 },
  { id: 2, role: "assistant", text: "结论：两条路可选。\n选项一：先做最小改动并跑回归。\n选项二：先暂停改需求再整体重排。\n推荐选一。", draftPrompt: null, createdAtMs: 1700000060000 },
];
function w5bHistoryRpc(turns) {
  return (a, p) => a.endsWith("chat:history") ? { ok: true, turns, total: turns.length } : defaultRpc(a, p);
}

test("Wave5B-1: prose wall splits into lead/list/notes, escapes payloads, and renders clickable option cards", async () => {
  const wallTurns = [{ id: 1, role: "user", text: "帮我拍板", createdAtMs: 1700000000000 }, { id: 2, role: "assistant", text: W5B_WALL, draftPrompt: null, createdAtMs: 1700000060000 }];
  const h = await mounted(w5bHistoryRpc(wallTurns));
  h.mountComposer(); openBubble(h); await sleep(60);
  const html = bubble(h).innerHTML;
  includes(html, '<div class="t3-comp-fmt-lead">', '<span class="t3-comp-fmt-tag">结论</span>', '<ul class="t3-comp-md-ul">');
  ok((html.match(/<li>/g) || []).length >= 3, "three '一是/二是/三是' lines render as list items");
  ok((html.match(/t3-comp-fmt-note/g) || []).length >= 2, "risk and advice lines render as notes");
  includes(html, "t3-comp-opt-cards", 'data-bubble-action="history-pick-option"', 'data-option-label="选项一"', 'data-option-label="选项二"', "is-rec", ">推荐</span>");
  includes(html, 'data-option-prompt="按「选项一」推进，请把下一步发给主 AI 的可执行指令整理好"');
  includes(html, "t3-comp-followups", 'data-bubble-action="followup-ask"', "展开细说", "帮我写给主 AI", "按推荐推进");
  const optBtns = bubble(h).querySelectorAll('[data-bubble-action="history-pick-option"]');
  eq(optBtns.length, 2, "two clickable option cards");
  includes(html, ">选项一：先做最小改动并跑回归</button>", ">选项二：先暂停改需求再整体重排</button>");
  h.instance.dispose();

  const evilTurns = [{ id: 9, role: "assistant", text: "结论：<script>alert(1)</script><img src=x onerror=alert(1)> **加粗**\n- 第一点\n- 第二点\n风险：<svg onload=alert(1)>\n建议：**先测**\n选项一：A\n选项二：B\n推荐选一", draftPrompt: null }];
  const h2 = await mounted(w5bHistoryRpc(evilTurns));
  h2.mountComposer(); openBubble(h2); await sleep(60);
  const evilHtml = bubble(h2).innerHTML;
  includes(evilHtml, "&lt;script&gt;alert(1)&lt;/script&gt;", "&lt;img src=x onerror=alert(1)&gt;", "<strong>加粗</strong>", "<strong>先测</strong>");
  excludes(evilHtml, "<script>", "<img src=x", "<svg onload");
  h2.instance.dispose();
});

test("Wave5B-2: pure chat has zero arrows/draft strips; tray draft card fill/copy/rephrase work, never auto-sends", async () => {
  const h = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  h.mountComposer(); openBubble(h); await sleep(60);
  const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h).querySelector(".t3-comp-pane-tray");
  ok(chatPane && trayPane, "split chat and tray panes rendered");
  excludes(chatPane.innerHTML, "t3-comp-turn-fill-arrow", "t3-comp-draft-strip", "给主 AI 的草稿", "填入主框", "明细ABC");
  const trayHtml = trayPane.innerHTML;
  eq((trayHtml.match(/class="t3-comp-draft-strip"/g) || []).length, 1, "one compact draft card in right tray");
  includes(trayHtml, "给主 AI 的草稿", ">填入主框</button>", ">复制</button>", ">换个说法</button>", '<pre class="t3-comp-bubble-draft">把报表导出来</pre>');
  excludes(trayHtml, "明细ABC");
  eq(bubble(h).querySelectorAll(".t3-comp-turn-fill-arrow").length, 0, "no inline fill arrows");
  eq(trayPane.querySelectorAll(".t3-comp-draft-card-btn").length, 3, "draft card has fill/copy/rephrase buttons");
  h.instance.dispose();

  const h2b = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  const comp2b = h2b.mountComposer(); openBubble(h2b); await sleep(60);
  const cardFill = bubble(h2b).querySelector(".t3-comp-pane-tray").querySelectorAll(".t3-comp-draft-card-btn").find((b) => b.getAttribute("data-bubble-action") === "history-fill-draft");
  ok(cardFill, "compact draft card fill button exists in tray");
  bubble(h2b).dispatch("click", { target: cardFill }); await sleep(60);
  eq(comp2b.calls.dispatch.at(-1)?.text, "把报表导出来", "compact card fill button fills only the plain draft");
  eq(rpcCalls(h2b, "analyze").length, 0, "fill never auto-sends");
  excludes(h2b.copied.join("\n"), "明细ABC");
  h2b.instance.dispose();

  const h3 = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  h3.mountComposer(); openBubble(h3); await sleep(60);
  const copyBtn = bubble(h3).querySelector(".t3-comp-pane-tray").querySelector('[data-bubble-action="history-copy-draft"]');
  ok(copyBtn, "copy button exists in tray");
  bubble(h3).dispatch("click", { target: copyBtn }); await sleep(40);
  ok(h3.copied.some((t) => t === "把报表导出来"), "copy button copies the plain draft");
  excludes(h3.copied.join("\n"), "明细ABC");
  h3.instance.dispose();

  const h4 = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  h4.mountComposer(); openBubble(h4); await sleep(60);
  const rephraseBtn = bubble(h4).querySelector(".t3-comp-pane-tray").querySelector('[data-bubble-action="history-rephrase-draft"]');
  ok(rephraseBtn, "rephrase button exists in tray");
  bubble(h4).dispatch("click", { target: rephraseBtn }); await sleep(80);
  eq(rpcCalls(h4, "rewrite").length, 1, "rephrase triggers companion:rewrite");
  eq(rpcCalls(h4, "rewrite").at(-1).text, "把报表导出来", "rephrase sends the plain draft text");
  h4.instance.dispose();
});

test("Wave5B-3: option cards and persistent 5-dim quick bar send real companion:analyze requests", async () => {
  const h = await mounted(w5bHistoryRpc(W5B_OPTION_TURNS));
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  const optBtns = bubble(h).querySelectorAll('[data-bubble-action="history-pick-option"]');
  eq(optBtns.length, 2, "two option cards");
  const second = optBtns.find((b) => b.getAttribute("data-option-label") === "选项二");
  ok(second, "second option card present");
  bubble(h).dispatch("click", { target: second }); await sleep(80);
  eq(rpcCalls(h, "analyze").length, 1, "option card dispatches one analyze");
  ok(String(rpcCalls(h, "analyze").at(-1).text).includes("按「选项二」推进"), "option click sends its prompt");
  eq(comp.calls.dispatch.length, 0, "option click never fills or sends the main composer");
  h.instance.dispose();

  const h2 = await mounted(w5bHistoryRpc(W5B_OPTION_TURNS));
  h2.mountComposer(); openBubble(h2); await sleep(60);
  const recommended = bubble(h2).querySelectorAll('[data-bubble-action="followup-ask"]').find((b) => String(b.getAttribute("data-followup-prompt")).startsWith("按「选项一」推进"));
  ok(recommended, "recommended followup chip present");
  const followupPrompts = bubble(h2).querySelectorAll('[data-bubble-action="followup-ask"]').map((b) => b.getAttribute("data-followup-prompt") || "");
  ok(followupPrompts.length === 3 && followupPrompts.some((p) => p.includes("展开细说")) && followupPrompts.some((p) => p.includes("主 AI")), "two base followups plus recommended option chip");
  bubble(h2).dispatch("click", { target: recommended }); await sleep(80);
  ok(String(rpcCalls(h2, "analyze").at(-1).text).includes("按「选项一」推进"), "recommended followup sends the recommended option");
  h2.instance.dispose();

  const h3 = await mounted();
  h3.mountComposer(); openBubble(h3); await sleep(60);
  const welcomeHtml = bubble(h3).innerHTML;
  excludes(welcomeHtml, "t3-comp-quick-bar");
  eq(bubble(h3).querySelectorAll('[data-bubble-action="bot-skill-run"]').length, 0, "persistent quick bar retired in V6");
  // V11 consolidates `/` menu to 3 core weapons; legacy /align still parses directly via ALL_SLASH_COMMANDS.
  setBubbleInput(h3, "/align"); bubbleAction(h3, "bubble-ask"); await sleep(80);
  eq(rpcCalls(h3, "analyze").length, 1, "typed /align sends analyze");
  const alignPayload = rpcCalls(h3, "analyze").at(-1);
  eq(alignPayload.intent, "bot:align", "armory item carries intent bot:align");
  eq(alignPayload.mode, "ask", "armory item uses ask mode");
  eq(alignPayload.text, "/align", "armory pick sends /align slash command");
  const skillBtn = h3.document.createElement("button");
  skillBtn.setAttribute("data-bubble-action", "bot-skill-run");
  skillBtn.setAttribute("data-skill-intent", "bot:align");
  bubble(h3).dispatch("click", { target: skillBtn }); await sleep(80);
  const expandedPayload = rpcCalls(h3, "analyze").at(-1);
  ok(String(expandedPayload.text).includes("目标") && String(expandedPayload.text).includes("边界与禁区") && String(expandedPayload.text).includes("拍板清单"), "bot:align prompt covers the five dimensions");
  h3.instance.dispose();
});

test("Wave5B-4: bot skills settings master/single toggles persist and disable / menu items", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith(":rewrite") && p?.mode === "enrich") {
      return {
        ok: true,
        analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "变种完成", refs: [] },
        enrich: {
          summary: `土豆姐 2 变种：${p.skillIntent ?? ""}`,
          gaps: [],
          variants: [
            { tone: "purple", title: "土豆姐变种一", focus: "结构破框", prompt: `变种一：${p.text}` },
            { tone: "violet", title: "土豆姐变种二", focus: "极端剪裁", prompt: `变种二：${p.text}` },
          ],
        },
        revision: 3,
      };
    }
    return defaultRpc(a, p);
  });
  await sleep(60);
  let html = pane(h, true).innerHTML;
  includes(html, "监工驯服技能（Bot Skills）", 'name="companionBotSkillsEnabled"', "需求与边界 5 维对齐", "防跑偏防偷懒监工", "架构与先删后加", "证据审查与搜索", "真实验收防假完成", "大白话结构化翻译");
  for (const id of ["align", "watch", "arch", "audit", "verify", "plain", "shift-left", "blast", "reframe", "chaos", "wish", "deslop"]) {
    includes(html, "/" + id, `name="companionBotSkill-${id}"`);
  }
  includes(html, "土豆姐·监工", "土豆姐·创意", "土豆姐·优化", "许愿式编程 5 维打磨", "左移焊死防复发", "混沌速写多原型赛马");
  ok(/name="companionBotSkillsEnabled"[^>]* checked/.test(html), "master toggle defaults on");
  ok(/name="companionBotSkill-align"[^>]* checked/.test(html), "skills default on");
  const defaults = h.hooks.narrowSettings({});
  eq(defaults.botSkills.enabled, true);
  deep(Array.from(defaults.botSkills.disabled), []);

  change(h, "BotSkillsEnabled", "", false); await sleep(100);
  deep(plain(rpcCalls(h, "config:set").at(-1).config.botSkills), { enabled: false, disabled: [] });
  html = pane(h, true).innerHTML;
  ok(!/name="companionBotSkillsEnabled"[^>]* checked/.test(html), "master toggle off is reflected");

  change(h, "BotSkillsEnabled", "", true); await sleep(100);
  change(h, "BotSkill-watch", "", false); await sleep(100);
  deep(plain(rpcCalls(h, "config:set").at(-1).config.botSkills), { enabled: true, disabled: ["watch"] });
  html = pane(h, true).innerHTML;
  ok(!/name="companionBotSkill-watch"[^>]* checked/.test(html), "watch skill unchecked");
  ok(/name="companionBotSkill-align"[^>]* checked/.test(html), "align skill remains checked");

  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  // V11 menu shows 3 core weapons; verify settings still toggle watch and disabled /watch stays blocked when typed.
  bubbleAction(h, "open-armory"); await sleep(40);
  eq(bubble(h).querySelectorAll("[data-armory-command]").length, 3);
  eq(bubble(h).querySelector('[data-armory-command="/watch"]'), null, "/watch hidden from consolidated 3-weapon menu");
  submitBubble(h, setBubbleInput(h, "/watch 核查")); await flushRpc();
  eq(rpcCalls(h, "analyze").length, 0, "typed disabled /watch cannot bypass settings");

  // Core skill /align and bot:align button keep going through companion:analyze.
  submitBubble(h, setBubbleInput(h, "/align 对齐边界")); await flushRpc();
  eq(rpcCalls(h, "analyze").at(-1).intent, "bot:align", "core /align stays on analyze");
  const alignBtn = h.document.createElement("button");
  alignBtn.setAttribute("data-bubble-action", "bot-skill-run");
  alignBtn.setAttribute("data-skill-intent", "bot:align");
  bubble(h).dispatch("click", { target: alignBtn }); await flushRpc();
  eq(rpcCalls(h, "analyze").at(-1).intent, "bot:align", "core bot:align button stays on analyze");
  const analyzeBeforePoteto = rpcCalls(h, "analyze").length;

  // @poteto skills route through companion:rewrite (variantMode=poteto2) into 2 purple/violet fill-only cards.
  setBubbleInput(h, "/wi"); await sleep(40);
  ok(bubble(h).querySelector('[data-armory-command="/wish"]'), "/wi autocompletes /wish");
  submitBubble(h, setBubbleInput(h, "/wish 用 5 维打磨审视当前架构")); await flushRpc(); await sleep(30);
  eq(rpcCalls(h, "analyze").length, analyzeBeforePoteto, "typed /wish never calls companion:analyze");
  const wishRw = rpcCalls(h, "rewrite").at(-1);
  eq(wishRw.mode, "enrich", "typed /wish uses enrich mode");
  eq(wishRw.variantMode, "poteto2", "typed /wish uses poteto2 variantMode");
  eq(wishRw.skillIntent, "bot:wish", "typed /wish passes skillIntent");
  eq(wishRw.text, "用 5 维打磨审视当前架构", "typed /wish passes rest text");
  eq(bubbleInput(h).value, "", "typed /wish clears askDraft");
  const wishTray = bubble(h).querySelector(".t3-comp-pane-tray");
  eq((wishTray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 2, "poteto2 renders 2 cards");
  includes(wishTray.innerHTML, "t3-comp-enrich-card is-purple", "t3-comp-enrich-card is-violet", "变种一：用 5 维打磨审视当前架构");
  const dispBefore = comp.calls.dispatch.length;
  bubble(h).dispatch("click", { target: wishTray.querySelector('[data-bubble-action="enrich-fill"]') }); await flushRpc(); await sleep(20);
  eq(comp.calls.dispatch.length, dispBefore + 1, "enrich-fill inserts into main composer only");
  eq(comp.calls.dispatch.at(-1).metas.composerClipboardEdit, "paste", "fill-only uses paste metadata");
  includes(comp.calls.dispatch.at(-1).text, "变种一：用 5 维打磨审视当前架构");
  bubble(h).dispatch("click", { target: wishTray.querySelector('[data-bubble-action="enrich-copy"]') }); await flushRpc(); await sleep(20);
  ok(h.copied.some(c => c.includes("变种一：用 5 维打磨审视当前架构")), "enrich-copy copies variant only");

  // Button bot:wish uses poteto2 with draft text (never fixed BOT_SKILL_PROMPTS) and zero analyze.
  bubbleAction(h, "single-pane-chat"); await sleep(20);
  setBubbleInput(h, "精简导出链路");
  const wishBtn = h.document.createElement("button");
  wishBtn.setAttribute("data-bubble-action", "bot-skill-run");
  wishBtn.setAttribute("data-skill-intent", "bot:wish");
  bubble(h).dispatch("click", { target: wishBtn }); await flushRpc(); await sleep(30);
  eq(rpcCalls(h, "analyze").length, analyzeBeforePoteto, "bot:wish button never calls companion:analyze");
  const wishBtnRw = rpcCalls(h, "rewrite").at(-1);
  eq(wishBtnRw.mode, "enrich"); eq(wishBtnRw.variantMode, "poteto2"); eq(wishBtnRw.skillIntent, "bot:wish");
  eq(wishBtnRw.text, "精简导出链路", "bot:wish button seeds from draft instead of fixed prompt");
  excludes(wishBtnRw.text, "启动许愿式编程");

  // Typed /shift-left routes to poteto2 too.
  bubbleAction(h, "single-pane-chat"); await sleep(20);
  submitBubble(h, setBubbleInput(h, "/shift-left 把反复犯错焊成 lint")); await flushRpc(); await sleep(30);
  eq(rpcCalls(h, "analyze").length, analyzeBeforePoteto, "typed /shift-left never calls companion:analyze");
  eq(rpcCalls(h, "rewrite").at(-1).variantMode, "poteto2");
  eq(rpcCalls(h, "rewrite").at(-1).skillIntent, "bot:shift-left");

  // armory-pick /deslop falls back to non-empty localized seed text and uses poteto2.
  bubbleAction(h, "single-pane-chat"); await sleep(20);
  setBubbleInput(h, "/des"); await sleep(40);
  const deslopItem = bubble(h).querySelector('[data-armory-command="/deslop"]');
  ok(deslopItem, "/des autocompletes /deslop");
  bubble(h).dispatch("click", { target: deslopItem }); await flushRpc(); await sleep(30);
  eq(rpcCalls(h, "analyze").length, analyzeBeforePoteto, "armory-pick /deslop never calls companion:analyze");
  const deslopRw = rpcCalls(h, "rewrite").at(-1);
  eq(deslopRw.mode, "enrich"); eq(deslopRw.variantMode, "poteto2"); eq(deslopRw.skillIntent, "bot:deslop");
  eq(deslopRw.text, "去屎山注释与规则瘦身", "empty /deslop falls back to localized skill name");

  // Disabling wish blocks both keyboard and button paths with zero RPC.
  change(h, "BotSkill-wish", "", false); await flushRpc();
  const analyzeBeforeDisabled = rpcCalls(h, "analyze").length;
  const rewriteBeforeDisabled = rpcCalls(h, "rewrite").length;
  submitBubble(h, setBubbleInput(h, "/wish 再次尝试")); await flushRpc();
  bubble(h).dispatch("click", { target: wishBtn }); await flushRpc();
  eq(rpcCalls(h, "analyze").length, analyzeBeforeDisabled, "disabled wish blocks analyze on both paths");
  eq(rpcCalls(h, "rewrite").length, rewriteBeforeDisabled, "disabled wish blocks rewrite on both paths");
  h.instance.dispose();
});

test("Wave5B-5: backend short IDs drive settings, slash menu and quick bar together", async t => {
  const botSkills = { enabled: true, disabled: ["watch"] };
  const h = await mounted((a, p) => a.endsWith("config:get") ? { ok: true, config: { ...SETTINGS, botSkills } } : defaultRpc(a, p));
  t.after(() => h.instance.dispose());
  h.mountComposer(); openBubble(h); await flushRpc();
  bubbleAction(h, "open-armory");
  const settings = pane(h, true);
  for (const id of ["watch", "align"]) {
    const off = id === "watch";
    eq(settings.querySelector(`[name="companionBotSkill-${id}"]`)?.checked, !off, id + " checkbox");
    eq(bubble(h).querySelector(`[data-armory-command="/${id}"]`), null, id + " hidden from 3-weapon menu");
  }
  const stale = h.document.createElement("button");
  stale.setAttribute("data-bubble-action", "bot-skill-run");
  stale.setAttribute("data-skill-intent", "bot:watch");
  bubble(h).dispatch("click", { target: stale });
  await flushRpc();
  eq(rpcCalls(h, "analyze").length, 0, "stale enabled button cannot bypass settings");
  submitBubble(h, setBubbleInput(h, "/watch 核查"));
  await flushRpc();
  eq(rpcCalls(h, "analyze").length, 0, "typed disabled skill cannot bypass settings");
  eq(bubbleInput(h).value, "/watch 核查");
  change(h, "BotSkillsEnabled", "", false); await flushRpc();
  deep(plain(rpcCalls(h, "config:set").at(-1).config.botSkills), { enabled: false, disabled: ["watch"] });
  eq(bubble(h).querySelectorAll('[data-bubble-action="bot-skill-run"]').length, 0);
  change(h, "BotSkillsEnabled", "", true); await flushRpc();
  change(h, "BotSkill-watch", "", true); await flushRpc();
  deep(plain(rpcCalls(h, "config:set").at(-1).config.botSkills), { enabled: true, disabled: [] });
  bubbleAction(h, "open-armory");
  eq(bubble(h).querySelectorAll("[data-armory-command]").length, 3);
});

test("Wave5B-5: merge back-to-back toggles at dequeue", async () => {
  const writes = await queued("config:set", h => {
    const inputs = pane(h, true).querySelectorAll("input");
    for (const id of ["watch", "arch"]) {
      const target = inputs.find(el => el.name.startsWith("companionBotSkill-") && el.name.endsWith(id));
      ok(target);
      target.checked = false;
      h.actions.change({ target });
    }
  });
  deep(plain(writes.map(p => p.config.botSkills)), [
    { enabled: true, disabled: ["watch"] }, { enabled: true, disabled: ["watch", "arch"] },
  ]);
});

test("Wave5B-5: mixed legacy IDs narrow to unique valid short IDs only", async t => {
  const h = await mounted();
  t.after(() => h.instance.dispose());
  const disabled = ["bot:watch", "watch", "bogus", "bot:bogus", "bot:bot:align", "bot:align", null, 1, "arch", "audit", "verify", "plain"];
  deep(plain(h.hooks.narrowSettings({ botSkills: { enabled: false, disabled } }).botSkills),
    { enabled: false, disabled: ["watch", "align", "arch", "audit", "verify", "plain"] });
  change(h, "BotSkill-bogus", "", false); await flushRpc();
  eq(rpcCalls(h, "config:set").length, 0);
});

test("Wave5B-5: stale shortcut cannot interrupt an in-flight supervision change", async t => {
  const gate = deferred();
  const h = await mounted((a, p) => a.endsWith("supervise:stop") ? gate.promise.then(() => defaultRpc(a, p)) : defaultRpc(a, p));
  t.after(() => { gate.resolve(); h.instance.dispose(); });
  h.mountComposer(); openBubble(h); await flushRpc();
  const target = h.document.createElement("button");
  target.setAttribute("data-bubble-action", "bot-skill-run");
  target.setAttribute("data-skill-intent", "bot:align");
  click(h, "supervise-stop"); await flushRpc();
  eq(h.instance.snapshot().companionBusy, "supervise");
  bubble(h).dispatch("click", { target }); await flushRpc();
  eq(rpcCalls(h, "analyze").length, 0);
});

const { extractProseOptions, formatCompanionBodyHtml } = require("../hud-ui/src/companion/chat-history.ts");
for (const text of [
  "我们之前对比了方案一和方案二，最后决定保持原样不做修改。",
  "选项10和选项20都已经下线了",
  "选项10：保持现有方案；选项20：整个架构重做",
  "方案AB：保持现有方案；方案CD：重新设计方案",
  "方案一 和 方案二 继续沿用之前的安排",
  "方案一：保持现状\n方案二：重做",
]) test("Wave5B-5: ordinary prose or insufficient detail yields no cards — " + text, () => {
  deep(extractProseOptions(text), []);
});

test("Wave5B-5: only explicit recommendations mark an option and notes never enter detail", () => {
  const short = "方案A：保持现状\n方案B：重做\n建议：用A类方案";
  ok(!extractProseOptions(short).some(o => o.recommended));
  const options = "方案A：保持现状\n方案B：重做架构";
  for (const note of ["建议：用A类方案", "风险：会延期", "注意：要备份", "推荐优先评估", "推荐AB"]) {
    deep(extractProseOptions(options + "\n  " + note), [
      { label: "方案A", detail: "保持现状", recommended: false },
      { label: "方案B", detail: "重做架构", recommended: false },
    ]);
  }
  deep(extractProseOptions("选项一：先做A\n选项二：先做B\n风险：...\n建议：..."), []);
  const detailed = "选项一：先做A验证\n选项二：先做B验证\n风险：...\n建议：...";
  eq(extractProseOptions(detailed)[1].detail, "先做B验证");
  deep(extractProseOptions(options + "\n推荐选择方案B。").map(o => o.recommended), [false, true]);
  deep(extractProseOptions(options + "\n推荐优先 选择 方案 B。").map(o => o.recommended), [false, true]);
});

test("Wave5B-5: long unbroken prose keeps 一是 inside words intact", () => {
  const text = "我们需要统一是否启用这个设置，唯一是时间需要再次确认，万一是误操作也能原路恢复。".repeat(2);
  eq(formatCompanionBodyHtml(text, String), `<div class="t3-comp-md-intro">${text}</div>`);
});

test("Wave5B-5: inline 拍板选项一 wall keeps lead, three bullets, two clickable cards and one recommendation", async t => {
  const text = "结论：这一步可以小步快跑。 一是先把需求边界写成三条红线，二是把架构改动限制在一个文件里，三是跑完回归再交出草稿。拍板选项一，先做最小改动并跑回归；选项二，先暂停改需求再整体重排。推荐选一。";
  const h = await mounted(w5bHistoryRpc([{ id: 1, role: "assistant", text }]));
  t.after(() => h.instance.dispose());
  h.mountComposer(); openBubble(h); await flushRpc();
  const html = bubble(h).innerHTML;
  includes(html, '<div class="t3-comp-fmt-lead">', '<ul class="t3-comp-md-ul">');
  eq((html.match(/<li>/g) || []).length, 3);
  eq((html.match(/class="t3-comp-opt-badge"/g) || []).length, 1);
  const cards = bubble(h).querySelectorAll('[data-bubble-action="history-pick-option"]');
  includes(html, ">选项一：先做最小改动并跑回归</button>", ">选项二：先暂停改需求再整体重排</button>");
  deep(cards.map(b => [b.getAttribute("data-option-label"), b.classList.contains("is-rec")]), [
    ["选项一", true], ["选项二", false],
  ]);
  bubble(h).dispatch("click", { target: cards[0] }); await flushRpc();
  includes(rpcCalls(h, "analyze").at(-1).text, "按「选项一」推进");
});

test("Wave5B-5: draft text has no delegated fill action", async t => {
  const h = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  t.after(() => h.instance.dispose());
  h.mountComposer(); openBubble(h); await flushRpc();
  const chatHtml = bubble(h).querySelector(".t3-comp-pane-chat").innerHTML;
  const trayHtml = bubble(h).querySelector(".t3-comp-pane-tray").innerHTML;
  excludes(chatHtml, "history-fill-draft", "t3-comp-draft-strip");
  includes(trayHtml, '<div class="t3-comp-draft-strip">', '<pre class="t3-comp-bubble-draft">把报表导出来</pre>');
  eq((trayHtml.match(/data-bubble-action="history-fill-draft"/g) || []).length, 1, "one tray fill button only");
});

test("Wave5B-5: draft copy rejection is handled without filling the composer", async t => {
  const h = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  t.after(() => h.instance.dispose());
  const comp = h.mountComposer(); openBubble(h); await flushRpc();
  let attempts = 0;
  h.ctx.copyText = async () => { attempts++; throw new Error("clipboard denied"); };
  bubbleAction(h, "history-copy-draft"); await flushRpc();
  eq(attempts, 1);
  eq(comp.calls.dispatch.length, 0);
});

// Phase 1B: the daemon owns prewarming. The HUD only consumes snapshots.
test("Phase1B-1: entering an idle thread restores a warm suggestion without a timer or a model call", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", analyzedThrough: 0,
      lastMessageAtMs: Date.now(), tabSuggestion: p.threadId === "warm" ? { sequence: 5, text: "已预热的建议" } : null };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  const timers = new Map();
  h.ctx.later = (fn, ms) => { timers.set(fn, ms); return fn; };
  h.ctx.cancelTimer = id => timers.delete(id);
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  local(h, "warm"); await flushRpc();
  includes(h.document.getElementById("t3-hud-prompt-ghost")?.textContent ?? "", "已预热的建议");
  eq(rpcCalls(h, "tab:predict").length, 0);
  eq(rpcCalls(h, "analyze").length, 0);
  eq(m.calls.dispatch.length, 0);
});

test("Phase1B-1b: a running edge revokes immediately, finish schedules at most three reads, scope change cancels them", async t => {
  let warm = true;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1",
      tabSuggestion: warm ? { sequence: 5, text: "后台完成" } : null };
    return defaultRpc(a, p);
  } });
  const timers = new Map(), delays = () => [...timers.values()].filter(ms => [400, 3000, 6500].includes(ms));
  h.ctx.later = (fn, ms) => { timers.set(fn, ms); return fn; };
  h.ctx.cancelTimer = id => timers.delete(id);
  const runtime = isRunning => h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning } });
  const fire = async ms => {
    const fn = [...timers.keys()].find(k => timers.get(k) === ms);
    ok(fn, "missing read at " + ms); timers.delete(fn); fn(); await flushRpc();
  };
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  const ghost = () => h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost()); runtime(true); eq(ghost(), null); warm = false;
  runtime(false); runtime(false);
  const before = rpcCalls(h, "thread:state").length;
  await fire(400); await fire(3000); warm = true; await fire(6500);
  ok(ghost()); eq(rpcCalls(h, "thread:state").length, before + 3); deep(delays(), []);
  runtime(true); runtime(false); await fire(400); ok(ghost()); deep(delays(), []);
  runtime(true); runtime(false); local(h, "next"); await flushRpc(); deep(delays(), []);
  runtime(true); runtime(false); h.instance.dispose(); deep(delays(), []);
  eq(rpcCalls(h, "tab:predict").length + rpcCalls(h, "analyze").length, 0);
});

test("Phase1B-2: slash opens an independent 17-command overlay (incl. /scout) between the scroll area and composer", async t => {
  const h = await mounted(w5bHistoryRpc(W5B_HISTORY_TURNS));
  t.after(() => h.instance.dispose()); h.mountComposer(); openBubble(h);
  bubbleAction(h, "open-armory");
  const root = bubble(h), slot = root.querySelector(".t3-comp-armory-slot");
  ok(slot); eq(slot.hidden, false);
  eq(slot.querySelectorAll("[data-armory-command]").length, 3);
  eq(root.querySelector(".t3-comp-bubble-dynamic").querySelectorAll("[data-armory-command]").length, 0);
  const html = root.innerHTML;
  ok(html.indexOf("t3-comp-bubble-scroll") < html.indexOf("t3-comp-armory-slot") && html.indexOf("t3-comp-armory-slot") < html.indexOf("t3-comp-composer"));
  const target = setBubbleInput(h, "/gr");
  eq(slot.querySelectorAll("[data-armory-command]").length, 1);
  root.dispatch("keydown", { key: "Escape", target, preventDefault() {} });
  eq(slot.hidden, true); eq(slot.innerHTML, ""); eq(bubbleInput(h), target);
});

test("Phase1B-3: Markdown hierarchy, safe inline formatting, sticky arrow, clean recommendation and no composer model dropdown", async t => {
  const text = "先对齐\n### **大标题**\n## 标题二\n1. 中标题\n- 小要点 `abc`\n• <script><img onerror=x>\n① **<svg onload=x>**\n选项一：保留本地数据\n选项二：另做一份备份。我建议选项一。";
  const h = await mounted(w5bHistoryRpc([{ id: 1, role: "assistant", text, draftPrompt: "纯文本" }]));
  t.after(() => h.instance.dispose()); h.mountComposer(); openBubble(h);
  const html = bubble(h).innerHTML;
  const chatHtml = bubble(h).querySelector(".t3-comp-pane-chat").innerHTML;
  const trayHtml = bubble(h).querySelector(".t3-comp-pane-tray").innerHTML;
  includes(chatHtml, "t3-comp-md-intro", '<h4 class="t3-comp-md-h"><strong>大标题</strong>', '<h4 class="t3-comp-md-h">标题二',
    'class="t3-comp-md-sub"', 'class="t3-comp-md-num">1.', '<ul class="t3-comp-md-ul">', '<span class="t3-comp-md-chip">abc</span>',
    "&lt;script&gt;&lt;img onerror=x&gt;", "<strong>&lt;svg onload=x&gt;</strong>");
  excludes(chatHtml, 'class="t3-comp-turn-grid"', 'class="t3-comp-right-rail"', ">↗</button>", "t3-comp-draft-strip", "填入主框", "t3-comp-draft-card-label");
  includes(trayHtml, "t3-comp-draft-strip", "填入主框", "给主 AI 的草稿");
  excludes(html, "<script>", "<img ", "<svg ", "🗑", "t3-comp-chat-clear-row");
  includes(chatHtml.slice(0, chatHtml.indexOf("t3-comp-bubble-scroll")), 'data-bubble-action="chat-clear"', ">清屏</button>");
  deep(extractProseOptions(text).map(o => [o.detail, o.recommended]), [["保留本地数据", true], ["另做一份备份", false]]);
  eq(Boolean(bubble(h).querySelector('[data-bubble-setting="modelOverride"]')), false);
  assert.match(h.styles.join(""), /\.t3-comp-right-rail\{[^}]*position:sticky;top:4px/);
});

test("Phase1B-4: waiting has only the head badge and L2 still takes precedence", async t => {
  const h = await mounted(); t.after(() => h.instance.dispose());
  eq(h.hooks.deriveMicroPill({ verdict: "waiting_user" }), null);
  eq(h.hooks.deriveMicroPill({ decisionKind: "ask_decision" }), null);
  eq(h.hooks.deriveMicroPill({ verdict: "waiting_user", autopilotSecs: 2 }).text, "⚡ 2s");
  includes(h.hooks.renderClaudePixelSvg("waiting_user"), ">?</text>");
  excludes(h.styles.join(""), ".t3-comp-micro-pill.is-ask");
});

test("Phase1B-5: waiting auto-opens a private discussion once per scope and sequence, never fills or sends", async t => {
  let seq = 7, sent = 0;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, sync: { sequence: seq, state: "waiting_user" }, analyzedThrough: 0 };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "继续私聊", refs: [] } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(), btn = h.document.createElement("button");
  btn.setAttribute("aria-label", "发送消息"); btn.click = () => sent++; m.shell.appendChild(btn);
  h.instance = await mountPlugin(h); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  const choices = () => bubble(h).querySelectorAll('[data-bubble-action="discussion-select"]');
  includes(bubble(h).innerHTML, "需先和你对齐（仅私聊探讨）", "记下并继续聊", "稍后", "推荐", "自定义");
  eq(choices().length, 4); deep(choices().map(b => b.getAttribute("aria-checked")), ["true", "false", "false", "false"]);
  eq(rpcCalls(h, "analyze").length, 0);
  bubbleAction(h, "discussion-later"); click(h, "refresh"); await flushRpc(); eq(bubble(h).innerHTML, "");
  local(h, "t2"); await flushRpc(); eq(choices().length, 4);
  bubbleAction(h, "close"); switchContext(h, { threadId: "t1", projectRoot: "/tmp/proj", environmentId: "local" }, "/tmp/proj"); await flushRpc(); eq(bubble(h).innerHTML, "");
  seq++; click(h, "refresh"); await flushRpc(); eq(choices().length, 4);
  w3bClick(h, choices()[1]); deep(choices().map(b => b.getAttribute("aria-checked")), ["false", "true", "false", "false"]);
  bubbleAction(h, "discussion-submit"); await flushRpc();
  deep(rpcCalls(h, "analyze").map(p => p.mode), ["ask"]); eq(rpcCalls(h, "analyze")[0].automatic, false);
  eq(m.calls.dispatch.length, 0); eq(sent, 0); eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0);
});

test("Phase1B-5b: structured discussion keeps the boundary and selected answer, escapes markup and isolates draft", async t => {
  const discussion = { boundary: "限本地 <img onerror=x>", question: "如何验证？", options: [
    { id: "one", label: "先跑定向测试", recommended: true }, { id: "two", label: "只看日志" }, { id: "three", label: "查证 <script>" },
  ] };
  const h = await mounted((a, p) => a.endsWith(":analyze") && p.mode !== "ask"
    ? { ok: true, analysis: { schema_version: 3, verdict: "missing_items", text: "待确认", discussion, suggested_reply: "不能填入", refs: [] } }
    : defaultRpc(a, p));
  const m = h.mountComposer(); t.after(() => { h.instance.dispose(); m.shell.remove(); });
  click(h, "analyze"); await flushRpc();
  includes(bubble(h).innerHTML, "限本地 &lt;img onerror=x&gt;", "如何验证？", "查证 &lt;script&gt;");
  excludes(bubble(h).innerHTML, "<img ", "<script>", "不能填入", 'data-bubble-action="primary"');
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  w3bClick(h, bubble(h).querySelectorAll('[data-bubble-action="discussion-select"]')[1]);
  bubbleAction(h, "discussion-submit"); await flushRpc();
  const ask = rpcCalls(h, "analyze").at(-1);
  eq(ask.mode, "ask"); includes(ask.text, "如何验证？", "只看日志"); excludes(ask.text, "先跑定向测试"); eq(m.calls.dispatch.length, 0);
});

test("Phase1B-5c: automatic discussion respects mute and delayed persisted opt-out, settings preserve sibling fields", async t => {
  for (const muted of [false, true]) {
    const gate = deferred();
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("config:get")) return gate.promise;
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), muted, sync: { sequence: 8, state: "waiting_user" } };
      return defaultRpc(a, p);
    } });
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    eq(bubble(h).innerHTML, "");
    gate.resolve({ config: { ...SETTINGS, supervision: { ...SETTINGS.supervision, autoPopupOnAsk: muted } } });
    await flushRpc(); eq(bubble(h).innerHTML, "");
    eq(h.hooks.narrowSettings({}).supervision.autoPopupOnAsk, true);
    includes(pane(h, true).innerHTML, 'name="companionAutoPopupOnAsk"', "待拍板/遗漏自动弹框探讨（默认开）");
    change(h, "AutoPopupOnAsk", "", false); await flushRpc();
    deep(plain(rpcCalls(h, "config:set").at(-1).config.supervision), { ...SETTINGS.supervision, autoPopupOnAsk: false });
  }
});

test("Phase1B-5d: a persisted structured decision blocks competing grey text, reopening or submitting it cannot write the main composer", async t => {
  const discussion = { boundary: "只做方案分析", question: "怎么取舍？", options: ["方案甲", "方案乙", "方案丙"] };
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true,
      lastFinal: { verdict: "missing_items", discussion }, tabSuggestion: { sequence: 5, text: "禁止恢复的灰字" } };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "只在私聊内讨论", suggested_reply: "禁止的主框草稿", refs: [] } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  includes(bubble(h).innerHTML, "只做方案分析", "方案丙");
  eq(Boolean(ghostAt(h)), false, "a discussion cannot restore the competing suggestion");
  bubbleAction(h, "discussion-submit"); await flushRpc();
  eq(Boolean(ghostAt(h)), false, "a private discussion reply cannot become a main-composer suggestion");
  includes(bubble(h).innerHTML, "只在私聊内讨论"); excludes(bubble(h).innerHTML, "禁止的主框草稿");
  bubbleAction(h, "close"); click(h, "refresh"); await flushRpc();
  eq(bubble(h).innerHTML, ""); eq(Boolean(ghostAt(h)), false); pressTab(m); eq(m.calls.dispatch.length, 0);
  deep(rpcCalls(h, "analyze").map(p => [p.mode, p.automatic]), [["ask", false]]);
});

test("Phase1B-5e: a disabled popup never opens on a background L2 decision, and cannot execute its draft", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("config:get")) return { config: { ...SETTINGS, supervision: { maxRounds: 3, l2AutoSendExperimental: true, autoPopupOnAsk: false } } };
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), ...candidate(10), supervisionLevel: "l2" };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { ...v3Execution, discussion: { boundary: "需先确认", question: "是否继续？" } }, executionDraft: FILL_TEMPLATE };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  deep(rpcCalls(h, "analyze").map(p => [p.mode, p.automatic]), [["director", true]]);
  eq(bubble(h).innerHTML, ""); eq(m.calls.dispatch.length, 0); eq(Boolean(ghostAt(h)), false);
  eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0);
});

test("Phase1B-1c: a slow history request does not delay the prewarmed suggestion", async t => {
  const gate = deferred();
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("chat:history")) return gate.promise;
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1",
      tabSuggestion: { sequence: 5, text: "无需等待历史" } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { gate.resolve({ turns: [] }); h.instance.dispose(); m.shell.remove(); });
  includes(ghostAt(h)?.textContent ?? "", "无需等待历史");
  m.editorEl.dispatch("keydown", { key: "Escape", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  gate.resolve({ turns: [] }); await flushRpc();
  eq(Boolean(ghostAt(h)), false); eq(m.calls.dispatch.length, 0);
  eq(rpcCalls(h, "analyze").length + rpcCalls(h, "tab:predict").length, 0);
});

test("Phase1B-3b: current answer prose stays in chat pane while compact draft controls live in right tray", async t => {
  const h = await mounted(); const m = h.mountComposer();
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  click(h, "analyze"); await flushRpc();
  const chatHtml = bubble(h).querySelector(".t3-comp-pane-chat").innerHTML;
  const trayHtml = bubble(h).querySelector(".t3-comp-pane-tray").innerHTML;
  excludes(chatHtml, "t3-comp-turn-grid", "t3-comp-right-rail", "t3-comp-turn-fill-arrow", "t3-comp-draft-strip", "填入主框", "给主 AI 的草稿");
  includes(trayHtml, "t3-comp-draft-strip", ">填入主框</button>", ">复制</button>", ">换个说法</button>");
  bubbleAction(h, "current-copy-draft"); await flushRpc();
  includes(h.copied.at(-1) ?? "", "请补齐并自测"); eq(m.calls.dispatch.length, 0);
  primary(h); await flushRpc();
  eq(m.calls.dispatch.length, 1); includes(m.calls.dispatch[0].text, "请补齐并自测");
  bubbleAction(h, "current-rephrase-draft"); await flushRpc();
  includes(rpcCalls(h, "rewrite").at(-1).text, "请补齐并自测"); eq(m.calls.dispatch.length, 1);
});

test("Phase1B-5f: a delayed L2 translation cannot reopen a dismissed or disabled discussion even if its verdict is complete", async t => {
  for (const enabled of [true, false]) {
    const gate = deferred();
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("config:get")) return { config: { ...SETTINGS, supervision: { maxRounds: 3, l2AutoSendExperimental: true, autoPopupOnAsk: enabled } } };
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), ...candidate(10, "waiting_user"), supervisionLevel: "l2" };
      if (a.endsWith(":analyze")) return gate.promise;
      return defaultRpc(a, p);
    } });
    const m = h.mountComposer(); h.instance = await mountPlugin(h);
    t.after(() => { h.instance.dispose(); m.shell.remove(); });
    deep(rpcCalls(h, "analyze").map(p => p.mode), ["translate_question"]);
    if (enabled) bubbleAction(h, "close");
    eq(bubble(h).innerHTML, "");
    gate.resolve({ ok: true, analysis: { ...v3Execution, verdict: "complete", text: "选哪个？", suggested_reply: "不能直发" }, executionDraft: FILL_TEMPLATE });
    await flushRpc();
    eq(bubble(h).innerHTML, ""); eq(m.calls.dispatch.length, 0); eq(Boolean(ghostAt(h)), false);
    eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0);
  }
});

test("Phase1B-5g: a manual question blocks old suggestions for this round and releases them on the next sequence", async t => {
  let seq = 8;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), ...candidate(seq, "idle"), supervisionLevel: "l1",
      tabSuggestion: { sequence: seq, text: "已预热" + seq } };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { schema_version: 3, verdict: "waiting_user", text: "选哪一项？", refs: [] } };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  includes(ghostAt(h)?.textContent ?? "", "已预热8");
  click(h, "analyze"); await flushRpc();
  bubbleAction(h, "discussion-later"); click(h, "refresh"); await flushRpc();
  eq(Boolean(ghostAt(h)), false); eq(bubble(h).innerHTML, "");
  seq++; click(h, "refresh"); await flushRpc();
  includes(ghostAt(h)?.textContent ?? "", "已预热9");
  eq(m.calls.dispatch.length, 0); eq(rpcCalls(h, "tab:predict").length, 0);
});

test("Phase1B-1d: a warm state cancels follow-up reads immediately even with the chat panel open and history pending", async t => {
  const gate = deferred(), scheduled = new Map();
  let warm = false;
  const h = createHarness({ rpcHandler(a, p) {
    if (warm && a.endsWith("chat:history")) return gate.promise;
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1",
      tabSuggestion: warm ? { sequence: 5, text: "已经预热" } : null };
    return defaultRpc(a, p);
  } });
  h.ctx.later = (fn, ms) => { scheduled.set(fn, ms); return fn; };
  h.ctx.cancelTimer = id => scheduled.delete(id);
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { gate.resolve({ turns: [] }); h.instance.dispose(); m.shell.remove(); });
  openBubble(h); warm = true;
  for (const isRunning of [true, false]) h.fireWindow("t3-hud-task-runtime", { taskRuntime: { isRunning } });
  const first = [...scheduled.keys()].find(fn => scheduled.get(fn) === 400);
  ok(first); scheduled.delete(first); first(); await flushRpc();
  includes(ghostAt(h)?.textContent ?? "", "已经预热");
  deep([...scheduled.values()].filter(ms => ms === 3000 || ms === 6500), []);
  eq(rpcCalls(h, "tab:predict").length + rpcCalls(h, "analyze").length, 0);
});

// Phase 1B R2 BLOCK-1: leaving a discussion must restore the normal chat and its request controls.
async function discussionWithHistory(t, intercept) {
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), sync: { sequence: 15, state: "waiting_user" } };
    if (a.endsWith("chat:history")) return { ok: true, turns: [{ id: 71, role: "user", text: "此前的私聊记录" }] };
    return intercept?.(a, p) ?? defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  includes(bubble(h).innerHTML, 'data-bubble-action="discussion-submit"');
  return { h, m };
}

for (const action of ["discussion-later", "view-chat"]) {
  test("Phase1B-R2 BLOCK-1: " + action + " exits discussion and restores history without another popup", async t => {
    const { h, m } = await discussionWithHistory(t);
    bubbleAction(h, action);
    if (action === "discussion-later") {
      eq(bubble(h).innerHTML, "");
      openBubble(h); await flushRpc();
      includes(bubble(h).innerHTML, "此前的私聊记录");
      bubbleAction(h, "view-chat");
    }
    includes(bubble(h).innerHTML, "此前的私聊记录");
    excludes(bubble(h).innerHTML, "discussion-submit", "discussion-select");
    bubbleAction(h, "close"); click(h, "refresh"); await flushRpc();
    eq(bubble(h).innerHTML, ""); eq(rpcCalls(h, "analyze").length, 0); eq(m.calls.dispatch.length, 0);
  });
}

for (const action of ["runAsk", "bot-skill-run", "bubble-rewrite", "quick-advisor", "bubble-handoff", "chat-clear"]) {
  test("Phase1B-R2 BLOCK-1: " + action + " leaves discussion immediately and keeps request feedback visible", async t => {
    const gate = deferred();
    const rpc = ({ "bubble-rewrite": "rewrite", "quick-advisor": "advisor:run", "bubble-handoff": "strategy:get", "chat-clear": "chat:clear" })[action] ?? "analyze";
    let requested = false;
    const { h, m } = await discussionWithHistory(t, a => requested && a === "companion:" + rpc ? gate.promise : null);
    t.after(() => gate.resolve({ ok: false, code: "CANCELLED" }));
    const before = rpcCalls(h, rpc).length;
    requested = true;
    if (action === "runAsk") submitBubble(h, setBubbleInput(h, "我想再问一个问题"));
    else if (action === "bot-skill-run") { const t = h.document.createElement("button"); t.setAttribute("data-bubble-action", "bot-skill-run"); t.setAttribute("data-skill-intent", "bot:align"); bubble(h).dispatch("click", { target: t }); }
    else if (action === "chat-clear") bubbleAction(h, action);
    else { setBubbleInput(h, "请帮我整理"); syntheticAction(h, action); }
    await flushRpc();
    eq(rpcCalls(h, rpc).length, before + 1);
    if (action === "runAsk") eq(rpcCalls(h, rpc).at(-1).mode, "director");
    if (action === "bot-skill-run") eq(rpcCalls(h, rpc).at(-1).intent, "bot:align");
    const pending = bubble(h).innerHTML;
    gate.resolve({ ok: false, code: "REDACTION_BLOCKED", error: "<img onerror=secret>" });
    await flushRpc();
    const failed = bubble(h).innerHTML;
    if (action !== "chat-clear") includes(pending, "t3-comp-bubble-loading", 'data-bubble-action="bubble-cancel"');
    includes(pending, "此前的私聊记录");
    includes(failed, "此前的私聊记录", 'class="t3-comp-bubble-error" role="alert"', "敏感信息");
    excludes(pending + failed, "discussion-submit", "discussion-select", "onerror=secret");
    excludes(failed, 'data-bubble-action="bubble-cancel"');
    eq(m.calls.dispatch.length, 0);
  });
}

test("Phase1B-R2 BLOCK-1: a request started from discussion can be cancelled before a late reply", async t => {
  const gate = deferred();
  const { h, m } = await discussionWithHistory(t, a => a === "companion:analyze" ? gate.promise : null);
  t.after(() => gate.resolve({}));
  submitBubble(h, setBubbleInput(h, "取消这个私聊请求")); await flushRpc();
  bubbleAction(h, "bubble-cancel"); await flushRpc();
  eq(rpcCalls(h, "cancel").length, 1);
  gate.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "已取消的迟到回复", refs: [] } });
  await flushRpc();
  includes(bubble(h).innerHTML, "此前的私聊记录");
  excludes(bubble(h).innerHTML, "已取消的迟到回复", "bubble-cancel", "discussion-submit");
  eq(m.calls.dispatch.length, 0);
});

test("Phase1B-R2 BLOCK-1: renderer separates loading/cancel/errors in chat pane and discussion in right tray", () => {
  const uiRequire = require("node:module").createRequire(path.join(REPO, "hud-ui/package.json"));
  const { outputFiles } = uiRequire("esbuild").buildSync({
    entryPoints: [path.join(REPO, "hud-ui/src/companion/bubble-render.ts")], bundle: true, write: false, format: "iife", globalName: "renderer",
  });
  const { renderBubbleDynamicMarkup, renderBubbleTrayMarkup, renderBubbleMarkup } = vm.runInNewContext(outputFiles[0].text + "\nrenderer");
  const { ctx } = createHarness();
  const vmData = { refs: [], discussionHtml: "<section>探讨卡仍在</section>", loadingText: "加载中 <script>", errorText: "出错 <img onerror=x>" };
  const chatMarkup = renderBubbleDynamicMarkup(vmData, ctx);
  includes(chatMarkup, "加载中 &lt;script&gt;", 'data-bubble-action="bubble-cancel"', 'role="alert"', "出错 &lt;img onerror=x&gt;");
  excludes(chatMarkup, "<script>", "<img ", "探讨卡仍在");
  const trayMarkup = renderBubbleTrayMarkup(vmData, ctx);
  includes(trayMarkup, "探讨卡仍在");
  const full = renderBubbleMarkup(vmData, ctx);
  ok(full.indexOf("bubble-cancel") < full.indexOf("探讨卡仍在"));
  ok(full.indexOf('role="alert"') < full.indexOf("探讨卡仍在"));
});

// Phase 2B — private project Wiki and high-risk decisions through the real bubble.
const phase2Alert = {
  sequence: 5, fingerprint: "fp-5", boundarySummary: "不要更改线上配置", question: "这次如何验证？", createdAtMs: 100,
  options: [{ id: "safe", label: "只看本地", recommended: true }, { id: "stop", label: "先暂停" }, { id: "more", label: "补充限制" }],
};
function phase2Wiki(overview = "## 目标说明\n- [小人锁定] 保持私有\n- [T3 Memory 只读] 保留约定") {
  const pages = { index: "内部目录", overview, boundaries: "禁止外发", progress: "联调进行中", log: "已完成第一期" };
  return {
    projectKey: "p1", isolated: true, wikiDir: null, riskAlert: null,
    docs: Object.entries(pages).map(([slug, bodyMd]) => ({ slug, bodyMd, title: slug, revision: 1, updatedAtMs: 100 })),
    hubMemory: { available: true, readonly: true, boundaryCount: 1, boundaries: [{ id: "b1", category: "规范", summary: "不改外部配置" }] },
  };
}
async function phase2Mount(t, intercept) {
  const h = createHarness({ rpcHandler: (a, p) => intercept(a, p) ?? defaultRpc(a, p) });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  return { h, m };
}
function phase2Tab(h, slug) { w3bClick(h, bubble(h).querySelector(`[data-wiki-slug="${slug}"]`), slug); }

test("Phase2-1: cards stay the lazy default, all four Wiki tabs and the log shortcut work", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase2Wiki() : null);
  openBubble(h); bubbleAction(h, "view-steward");
  const layers = ["第 1 层 · 项目战略卡", "第 2 层 · 当前会话工作态", "第 3 层 · 监工观察"];
  includes(bubble(h).innerHTML, ...layers, "记忆卡片", "项目 Wiki 规范", "项目日志");
  eq(rpcCalls(h, "wiki:get").length, 1);
  bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  const req = rpcCalls(h, "wiki:get")[0];
  eq(req.scope.threadId, "t1"); eq(req.projectRoot, "/tmp/proj");
  includes(bubble(h).innerHTML, "🔒 小人私有自动 Wiki · 主会话默认 0 感知", "T3 Memory 只读 · 1 条边界",
    "需求规格", "概览架构", "红线边界", "当前进度", "项目日志");
  deep(bubble(h).querySelectorAll('[data-bubble-action="wiki-tab"]').map(el => el.getAttribute("data-wiki-slug")), ["requirements", "overview", "boundaries", "progress", "log"]);
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "t3-comp-md-h", "目标说明", "t3-comp-wiki-src-lock", "t3-comp-wiki-src-hub");
  excludes(bubble(h).innerHTML, ...layers, "内部目录");
  phase2Tab(h, "boundaries"); includes(bubble(h).innerHTML, "禁止外发", "不改外部配置");
  phase2Tab(h, "progress"); includes(bubble(h).innerHTML, "联调进行中");
  phase2Tab(h, "log"); includes(bubble(h).innerHTML, "已完成第一期");
  bubbleAction(h, "wiki-mode-cards"); includes(bubble(h).innerHTML, ...layers);
  bubbleAction(h, "wiki-open-log"); await flushRpc(); includes(bubble(h).innerHTML, "已完成第一期");
  eq(rpcCalls(h, "wiki:get").length, 1);
});

test("Phase2-1b: loading, malformed response, retry, missing document and disconnected Memory", async t => {
  const gate = deferred(); let reads = 0;
  const { h } = await phase2Mount(t, a => a !== "companion:wiki:get" ? null : ++reads === 1 ? gate.promise :
    { ...phase2Wiki(), docs: [{ slug: "bogus", bodyMd: "不能显示" }], hubMemory: { available: false, readonly: true, boundaryCount: 0, boundaries: [] } });
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki");
  includes(bubble(h).innerHTML, 'role="status"');
  gate.resolve({ docs: "garbage" }); await flushRpc();
  includes(bubble(h).innerHTML, 'role="alert"', "重试");
  bubbleAction(h, "wiki-refresh"); await flushRpc();
  includes(bubble(h).innerHTML, "未连接 T3 Memory", "暂无"); excludes(bubble(h).innerHTML, "不能显示", 'role="alert"');
  eq(reads, 2);
});

test("Phase2-2: late Wiki reads cannot cross a thread change or overwrite a newer refresh", async t => {
  const stale = deferred(), slow = deferred(); let reads = 0;
  const { h } = await phase2Mount(t, (a, p) => {
    if (a !== "companion:wiki:get") return null;
    if (p.scope.threadId === "t1") return stale.promise;
    return ++reads === 1 ? slow.promise : phase2Wiki("新会话最新内容");
  });
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  local(h, "t2"); await flushRpc(); ensureBubbleOpen(h); bubbleAction(h, "view-steward");
  includes(bubble(h).innerHTML, "第 1 层 · 项目战略卡");
  bubbleAction(h, "wiki-mode-wiki"); await flushRpc(); bubbleAction(h, "wiki-refresh"); await flushRpc();
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "新会话最新内容");
  slow.resolve(phase2Wiki("同会话旧内容")); stale.resolve(phase2Wiki("跨项目旧内容")); await flushRpc();
  includes(bubble(h).innerHTML, "新会话最新内容"); excludes(bubble(h).innerHTML, "同会话旧内容", "跨项目旧内容");
  eq(rpcCalls(h, "wiki:get").length, 3);
});

test("Phase2-3: Wiki Markdown, read-only boundaries, drawer and private choices escape hostile input", async t => {
  const evil = '<img onerror=boom><script>boom</script>';
  const riskAlert = { ...phase2Alert, boundarySummary: "红线" + evil, question: "问题" + evil,
    options: [{ id: 'a" onclick="boom', label: "选项" + evil }] };
  const wiki = phase2Wiki("## [小人锁定] " + evil + "\n**[T3 Memory 只读]**");
  wiki.hubMemory.boundaries[0].summary = "外部" + evil;
  const { h } = await phase2Mount(t, (a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), riskAlert } : a.endsWith("wiki:get") ? wiki : null);
  includes(bubble(h).innerHTML, "红线&lt;img", "选项&lt;img", "问题&lt;img");
  includes(pane(h).innerHTML, "红线&lt;img", "待拍板");
  excludes(pane(h).innerHTML + bubble(h).innerHTML, "<img onerror", "<script>", ' onclick="boom');
  bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "t3-comp-wiki-src-lock", "t3-comp-wiki-src-hub", "&lt;script&gt;boom");
  excludes(bubble(h).innerHTML, "<img onerror", "<script>");
  phase2Tab(h, "boundaries"); includes(bubble(h).innerHTML, "外部&lt;img"); excludes(bubble(h).innerHTML, "<img onerror", "<script>");
});

test("Phase2-4: high-risk decisions use only private ask, dismiss by identity and dedupe across refresh", async t => {
  let riskAlert = phase2Alert, sent = 0;
  const { h, m } = await phase2Mount(t, (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), riskAlert, tabSuggestion: { sequence: 5, text: "冲突的草稿" } };
    if (a.endsWith("wiki:dismissAlert")) return { dismissed: true };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "收到私聊", suggested_reply: "绝不写入主框", refs: [] } };
  });
  const btn = h.document.createElement("button"); btn.setAttribute("aria-label", "发送消息"); btn.click = () => sent++; m.shell.appendChild(btn);
  const choices = () => bubble(h).querySelectorAll('[data-bubble-action="discussion-select"]');
  includes(bubble(h).innerHTML, riskAlert.boundarySummary, riskAlert.question, "只看本地", "先暂停", "补充限制");
  deep(choices().map(el => el.getAttribute("aria-checked")), ["true", "false", "false", "false"]);
  w3bClick(h, choices()[1]); click(h, "refresh"); await flushRpc();
  deep(choices().map(el => el.getAttribute("aria-checked")), ["false", "true", "false", "false"]);
  bubbleAction(h, "discussion-submit"); await flushRpc();
  const asks = rpcCalls(h, "analyze"); deep(asks.map(p => [p.mode, p.automatic]), [["ask", false]]);
  includes(asks[0].text, riskAlert.boundarySummary, riskAlert.question, "先暂停"); excludes(asks[0].text, "只看本地");
  includes(bubble(h).innerHTML, "收到私聊"); excludes(bubble(h).innerHTML, "绝不写入主框", "discussion-submit");
  bubbleAction(h, "close"); click(h, "refresh"); await flushRpc(); eq(bubble(h).innerHTML, "");
  riskAlert = { ...phase2Alert, fingerprint: "fp-6" }; click(h, "refresh"); await flushRpc();
  bubbleAction(h, "discussion-later"); click(h, "refresh"); await flushRpc(); eq(bubble(h).innerHTML, "");
  deep(rpcCalls(h, "wiki:dismissAlert").map(p => [p.scope.threadId, p.sequence, p.fingerprint]), [["t1", 5, "fp-5"], ["t1", 5, "fp-6"]]);
  eq(rpcCalls(h, "analyze").length, 1); eq(Boolean(ghostAt(h)), false); pressTab(m);
  eq(m.calls.dispatch.length, 0); eq(sent, 0); eq(rpcCalls(h, "session:apply").filter(p => p.op === "claimL2Attempt").length, 0);
});

test("Phase2-4b: malformed risks never open a decision, a new valid one interrupts an open view only once", async t => {
  let riskAlert = { ...phase2Alert, options: [{ id: "x", label: " " }] };
  const { h } = await phase2Mount(t, (a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), riskAlert } : null);
  eq(bubble(h).innerHTML, ""); openBubble(h);
  riskAlert = { ...phase2Alert, options: phase2Alert.options.map(o => ({ ...o, recommended: true })) };
  click(h, "refresh"); await flushRpc();
  includes(bubble(h).innerHTML, riskAlert.question); eq(bubble(h).innerHTML.match(/t3-comp-opt-badge/g)?.length, 1);
  bubbleAction(h, "view-chat"); click(h, "refresh"); await flushRpc(); excludes(bubble(h).innerHTML, "discussion-submit");
  eq(rpcCalls(h, "wiki:dismissAlert").length, 0);
});

test("Phase2-5: opt-out suppresses risk popups and remote decisions never write a dismissal", async t => {
  let enabled = false;
  const { h, m } = await phase2Mount(t, (a, p) => {
    if (a.endsWith("config:get")) return { config: { ...SETTINGS, supervision: { ...SETTINGS.supervision, autoPopupOnAsk: enabled } } };
    if (a.endsWith("thread:state") || a.endsWith(report)) return { ...defaultRpc(a, p), riskAlert: phase2Alert };
    if (a.endsWith("wiki:get")) return phase2Wiki();
  });
  eq(bubble(h).innerHTML, ""); includes(pane(h).innerHTML, phase2Alert.boundarySummary);
  enabled = true; change(h, "AutoPopupOnAsk", "", true); await flushRpc();
  h.hooks.readRemoteProjection = id => fakeRemotePayload(id);
  for (const [i, action] of ["discussion-later", "discussion-submit"].entries()) {
    switchContext(h, { ...remote, threadId: "r" + i, projectRoot: "/private" }, "/private"); await flushRpc();
    includes(bubble(h).innerHTML, phase2Alert.boundarySummary);
    bubbleAction(h, action); await flushRpc(); eq(rpcCalls(h, "wiki:dismissAlert").length, 0);
  }
  deep(rpcCalls(h, "analyze").map(p => [p.threadId, p.mode, p.automatic]), [["r1", "ask", false]]);
  bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-open-log"); await flushRpc();
  const read = rpcCalls(h, "wiki:get").at(-1); eq(read.remote, true); deep(Object.keys(read.scope).sort(), scopeKeys);
  excludes(JSON.stringify(read), "projectRoot", "/private", "fallbackCwd"); eq(m.calls.dispatch.length, 0);
});

test("Phase2-6: one new Wiki module fits the companion source budget", () => {
  const files = fs.readdirSync(path.join(REPO, "hud-ui/src/companion")).filter(f => f.endsWith(".ts"));
  eq(files.length, 31); ok(files.includes("wiki-panel.ts"));
  for (const file of files) {
    const cap = file === "index.ts" ? 320 : file === "wiki-panel.ts" ? 450 : 500;
    ok(compLines(file) <= cap, file + " exceeds " + cap);
    assert.doesNotMatch(compSrc(file), /\bas\s+any\b|\bas\s+unknown\s+as\b|@ts-ignore|\beval\s*\(|new\s+Function\s*\(|document\.write\s*\(|\binsertAdjacentHTML\b/);
  }
});

test("Phase2-4c: slow chat history must not delay a risk decision or block its private answer", async t => {
  const history = deferred(), dismiss = deferred();
  const { h, m } = await phase2Mount(t, (a, p) => {
    if (a.endsWith("chat:history")) return history.promise;
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), riskAlert: phase2Alert };
    if (a.endsWith("wiki:dismissAlert")) return dismiss.promise;
    if (a.endsWith(":analyze")) return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "私聊答复", refs: [] } };
  });
  t.after(() => { history.resolve({ turns: [] }); dismiss.resolve({ dismissed: false }); });
  includes(bubble(h).innerHTML, phase2Alert.question);
  bubbleAction(h, "discussion-submit"); await flushRpc();
  includes(bubble(h).innerHTML, "私聊答复"); eq(rpcCalls(h, "wiki:dismissAlert").length, 1);
  deep(rpcCalls(h, "analyze").map(p => [p.mode, p.automatic]), [["ask", false]]);
  history.resolve({ turns: [] }); dismiss.resolve({ ok: false, code: "ALERT_GONE" }); await flushRpc();
  includes(bubble(h).innerHTML, "私聊答复"); excludes(bubble(h).innerHTML, "discussion-submit"); eq(m.calls.dispatch.length, 0);
});

test("Phase2-4d: manual questions, Bot Skills and quick checks leave a risk card without losing feedback", async t => {
  for (const action of ["runAsk", "bot-skill-run", "quick-check"]) {
    const gate = deferred();
    const { h, m } = await phase2Mount(t, (a, p) => {
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), riskAlert: phase2Alert };
      if (a.endsWith(":analyze")) return gate.promise;
    });
    includes(bubble(h).innerHTML, phase2Alert.question);
    if (action === "runAsk") submitBubble(h, setBubbleInput(h, "只问私聊"));
    else if (action === "bot-skill-run") { const t = h.document.createElement("button"); t.setAttribute("data-bubble-action", "bot-skill-run"); t.setAttribute("data-skill-intent", "bot:align"); bubble(h).dispatch("click", { target: t }); }
    else syntheticAction(h, action);
    await flushRpc();
    includes(bubble(h).innerHTML, "t3-comp-bubble-loading", "bubble-cancel"); excludes(bubble(h).innerHTML, "discussion-submit");
    gate.resolve({ ok: false, code: "REDACTION_BLOCKED" }); await flushRpc();
    includes(bubble(h).innerHTML, 'role="alert"', "敏感信息"); excludes(bubble(h).innerHTML, "discussion-submit");
    eq(rpcCalls(h, "wiki:dismissAlert").length, 0); eq(m.calls.dispatch.length, 0);
  }
});

test("Phase2-1c: reopening Memory starts with cards, leaving the current thread clears its cached Wiki", async t => {
  const { h } = await phase2Mount(t, (a, p) => a.endsWith("wiki:get") ? phase2Wiki("目标项目 " + p.scope.threadId) : null);
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "目标项目 t1");
  bubbleAction(h, "view-chat"); bubbleAction(h, "view-steward");
  includes(bubble(h).innerHTML, "快速接手与交接包"); excludes(bubble(h).innerHTML, "t3-comp-wiki-body");
  local(h, "t2"); await flushRpc(); ensureBubbleOpen(h); bubbleAction(h, "view-steward");
  excludes(bubble(h).innerHTML, "目标项目 t1", "只读 1");
  bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "目标项目 t2"); excludes(bubble(h).innerHTML, "目标项目 t1");
});

test("Phase2-4e: a late local dismissal cannot clear the next risk, even with matching sequence", async t => {
  let riskAlert = phase2Alert; const gate = deferred();
  const { h } = await phase2Mount(t, (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), riskAlert };
    if (a.endsWith("wiki:dismissAlert")) return gate.promise;
  });
  bubbleAction(h, "discussion-later");
  riskAlert = { ...phase2Alert, fingerprint: "new-risk", question: "新的高风险冲突", options: [{ id: "a", label: "停止" }, { id: "b", label: "调整", recommended: true }] };
  click(h, "refresh"); await flushRpc(); gate.resolve({ dismissed: true }); await flushRpc();
  includes(bubble(h).innerHTML, riskAlert.question);
  deep(bubble(h).querySelectorAll('[data-bubble-action="discussion-select"]').map(el => el.getAttribute("aria-checked")), ["false", "true", "false"]);
  bubbleAction(h, "discussion-submit"); await flushRpc();
  includes(rpcCalls(h, "analyze").at(-1).text, riskAlert.question, "调整");
  deep(rpcCalls(h, "wiki:dismissAlert").map(p => p.fingerprint), ["fp-5", "new-risk"]);
});

// Interaction regressions exercise the shipped bundle and its real delegated events.
test("CompanionUI: private discussion follows history and keeps custom option + private submit", async t => {
  const { h, m } = await discussionWithHistory(t);
  const html = bubble(h).innerHTML;
  includes(html, "此前的私聊记录", 'class="t3-comp-discussion"', "自定义", "记下并继续聊");
  ok(html.indexOf("此前的私聊记录") < html.indexOf('class="t3-comp-discussion"'));
  const card = html.slice(html.indexOf('class="t3-comp-discussion"'), html.indexOf("</section>", html.indexOf('class="t3-comp-discussion"')));
  includes(card, 'data-bubble-action="discussion-later"', "稍后", 'data-discussion-id="custom"', "记下并继续聊");
  bubbleAction(h, "view-chat"); await flushRpc();
  includes(bubble(h).innerHTML, "此前的私聊记录");
  eq(m.calls.dispatch.length + rpcCalls(h, "analyze").length, 0);
});

for (const via of ["close", "outside", "Escape", "mascot"]) {
  test("CompanionUI: " + via + (via === "outside" ? " keeps the floating workbench and risk card open" : " clears the local risk card without acknowledging it"), async t => {
    const { h, m } = await phase2Mount(t, (a, p) => a.endsWith("thread:state")
      ? { ...defaultRpc(a, p), riskAlert: phase2Alert } : w7bChatRpc(a, p));
    includes(bubble(h).innerHTML, "discussion-submit");
    if (via === "close") bubbleAction(h, "close");
    if (via === "outside") {
      h.document.body.dispatch("click", { target: h.document.body });
      ok(bubble(h).innerHTML.includes("discussion-submit"), "outside click must not close the persistent floating workbench");
      eq(rpcCalls(h, "wiki:dismissAlert").length, 0);
      eq(m.calls.dispatch.length + rpcCalls(h, "analyze").length, 0);
      return;
    }
    if (via === "Escape") bubble(h).dispatch("keydown", { target: bubbleInput(h), key: "Escape" });
    if (via === "mascot") openBubble(h);
    eq(bubble(h).innerHTML, "");
    openBubble(h); await flushRpc();
    includes(bubble(h).innerHTML, "第一句历史问题"); excludes(bubble(h).innerHTML, "discussion-submit");
    eq(rpcCalls(h, "wiki:dismissAlert").length, 0);
    eq(m.calls.dispatch.length + rpcCalls(h, "analyze").length, 0);
  });
}

test("CompanionUI: tray .t3-comp-draft-card-btn fills during private waiting_user while inline arrow stays absent and guards stay active", async t => {
  const { h, m } = await phase2Mount(t, (a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { schema_version: 3, verdict: "waiting_user", text: "私聊中待确认", refs: [] } } : w7bChatRpc(a, p));
  click(h, "analyze"); await flushRpc();
  includes(bubble(h).querySelector(".t3-comp-pane-tray").innerHTML, "discussion-submit");
  eq(bubble(h).querySelector(".t3-comp-turn-fill-arrow"), null, "inline chat fill arrow removed in V5");
  bubbleAction(h, "view-chat");
  const fill = () => w3bClick(h, bubble(h).querySelector(".t3-comp-pane-tray").querySelector(".t3-comp-draft-card-btn"));
  fill(); await flushRpc();
  deep(m.calls.dispatch.map(d => d.text), ["把报表导出来"]); deep(h.copied, []);
  m.shell.setAttribute("data-answering-question", "true");
  fill(); await flushRpc();
  eq(m.calls.dispatch.length, 1); deep(h.copied, ["把报表导出来"]);
  includes(h.toasts.at(-1), "AI 正在等你回答", "已复制到剪贴板");
});

test("CompanionUI: unchanged 600ms refresh and menu repaint keep live draft nodes; same-id edits invalidate all old actions", async t => {
  let turns = W7B_T1_TURNS;
  const timers = new Map();
  const h = createHarness({ rpcHandler: (a, p) => w5bHistoryRpc(turns)(a, p) });
  h.ctx.later = (fn, ms) => { timers.set(fn, ms); return fn; };
  h.ctx.cancelTimer = fn => timers.delete(fn);
  const m = h.mountComposer(); h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  openBubble(h);
  const buttons = () => bubble(h).querySelectorAll(".t3-comp-draft-card-btn");
  const original = buttons(), gen = original[0].getAttribute("data-history-gen");
  eq(original.length, 3);
  const tick = async () => {
    const reads = rpcCalls(h, "chat:history").length;
    h.fireWindow("t3-hub-sse-event", { event: "resync" });
    const fn = [...timers.keys()].find(cb => timers.get(cb) === 600);
    ok(fn); timers.delete(fn); fn(); await flushRpc();
    eq(rpcCalls(h, "chat:history").length, reads + 1);
  };
  await tick();
  eq(buttons()[0].getAttribute("data-history-gen"), gen, "identical RPC history keeps its generation");
  ok(buttons().every((b, i) => b === original[i]), "refresh must preserve mouse-down targets");
  bubbleAction(h, "open-armory"); const command = bubble(h).querySelector("[data-armory-command]");
  await tick();
  ok(command && bubble(h).querySelector("[data-armory-command]") === command, "unchanged slash menu stays mounted");
  ok(buttons()[0] === original[0], "menu repaint must not detach draft buttons");
  turns = [turns[0], { ...turns[1], draftPrompt: "修改过的同一条草稿" }];
  await tick();
  ok(Number(buttons()[0].getAttribute("data-history-gen")) > Number(gen));
  for (const old of original) w3bClick(h, old);
  await flushRpc();
  deep(h.toasts.slice(-3), Array(3).fill("当前对话刚刷新，请再点一次。"));
  eq(m.calls.dispatch.length + h.copied.length + rpcCalls(h, "rewrite").length, 0);
  w3bClick(h, buttons()[0]); eq(m.calls.dispatch[0].text, "修改过的同一条草稿");
});

for (const action of ["history-fill-draft", "history-copy-draft", "history-rephrase-draft"]) {
  test("CompanionUI: " + action + " explains silent scope changes without acting on the old thread", async t => {
    const { h, m } = await phase2Mount(t, w7bChatRpc);
    openBubble(h); const old = w3bBtn(h, action);
    w6bMoveSilently(h); w3bClick(h, old); await flushRpc();
    eq(h.toasts.at(-1), "当前对话刚刷新，请再点一次。");
    eq(m.calls.dispatch.length + h.copied.length + rpcCalls(h, "rewrite").length, 0);
  });
}

test("CompanionUI: blocked and busy fills announce the cause and clipboard outcome", async t => {
  const gate = deferred();
  const { h, m } = await phase2Mount(t, (a, p) => a.endsWith(":analyze") ? gate.promise : w7bChatRpc(a, p));
  t.after(() => gate.resolve(defaultRpc("companion:analyze")));
  openBubble(h); m.view.state.doc = makeDoc("已有内容", false);
  for (const copied of [true, false]) {
    if (!copied) h.ctx.copyText = async () => { throw new Error("denied"); };
    bubbleAction(h, "history-fill-draft"); await flushRpc();
    const outcome = copied ? "已复制到剪贴板" : "复制也失败了";
    includes(bubble(h).innerHTML, "输入框里已经有字了", outcome);
    includes(h.toasts.at(-1) ?? "", "输入框里已经有字了", outcome);
  }
  click(h, "analyze"); await flushRpc(); bubbleAction(h, "history-fill-draft");
  includes(h.toasts.at(-1), "正在处理中，请稍后再填入");
  eq(m.calls.dispatch.length, 0); deep(h.copied, ["把报表导出来"]);
});

test("CompanionUI: scroll area reserves space below the final draft strip", async t => {
  const { h } = await phase2Mount(t, w7bChatRpc);
  assert.match(cssOf(h), /\.t3-comp-bubble-scroll\{[^}]*padding-bottom:18px/);
});

const screenshotOptions = "1. **选项一：先亲手点验** - 您点一遍小人、斜杠菜单和规范记事本，顺手就收尾，别扭处再定怎么改\n2. **选项二：先收紧检测再点验** - 先把隐晦漏报补严再试，稳一点但慢，还可能动到已验收的做法\n3. **选项三：直接对外发布** - 没亲手确认就发布，万一排版别扭要返工，风险最大\n推荐：选一，先看实感再决定收紧或发布。";
test("CompanionUI: screenshot options render as three clean cards with just the first recommended", () => {
  const { renderOptionCardsHtml } = require("../hud-ui/src/companion/chat-history.ts");
  const html = renderOptionCardsHtml(screenshotOptions, createHarness().ctx.esc);
  eq((html.match(/data-bubble-action="history-pick-option"/g) || []).length, 3);
  excludes(html, "**", "2.", "3.", "disabled", "先看实感");
  includes(html, 'class="t3-comp-opt-card is-rec" data-bubble-action="history-pick-option" data-option-label="选项一"', "先亲手点验 - 您点一遍", "先收紧检测再点验", "直接对外发布");
  eq((html.match(/t3-comp-opt-card is-rec/g) || []).length, 1);
  for (const prefix of [" 2. **", " 3) **", "\n- **", "\n* **", " 2、"]) {
    const raw = "选项一：**先做好** __备份__ `v2.1`" + prefix + "选项二：检查全部数据**";
    deep(extractProseOptions(raw).map(o => o.detail), ["先做好 备份 v2.1", "检查全部数据"]);
  }
});

test("CompanionUI: history options are disabled only while busy", async t => {
  const gate = deferred();
  const { h } = await phase2Mount(t, (a, p) => a.endsWith(":analyze") ? gate.promise : w5bHistoryRpc(W5B_OPTION_TURNS)(a, p));
  openBubble(h);
  const disabled = () => bubble(h).querySelectorAll('[data-bubble-action="history-pick-option"]').map(b => b.disabled);
  deep(disabled(), [false, false]);
  click(h, "analyze"); await flushRpc(); const pending = disabled();
  gate.resolve(defaultRpc("companion:analyze")); await flushRpc();
  deep(pending, [true, true]); deep(disabled(), [false, false]);
});

test("CompanionUI: inline memory edit keeps text, focus and selection across a real repaint", async t => {
  const strategy = strategyFixture();
  const { h } = await phase2Mount(t, (a, p) => a.endsWith("strategy:get") ? strategy(a, p) : null);
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "memory-edit-rule");
  const edit = () => bubble(h).querySelector('[data-memory-edit-input="true"]');
  const original = edit(), draft = '尚未保存 "新约定" & 边界';
  original.focus(); original.value = draft; original.selectionStart = 2; original.selectionEnd = 6;
  bubble(h).dispatch("input", { target: original });
  bubbleAction(h, "memory-pack-toggle");
  const next = edit(); ok(next && next !== original, "a new input must have been rendered");
  eq(next.value, draft); ok(h.document.activeElement === next);
  deep([next.selectionStart, next.selectionEnd], [2, 6]);
  eq(bubbleInput(h).value, "");
  bubbleAction(h, "memory-cancel-edit"); bubbleAction(h, "memory-edit-rule");
  ok(edit().value !== draft, "cancel must discard this edit");
});

test("CompanionUI: Escape prioritizes slash menu, preserves IME, text and docking, then closes from buttons and empty fields", async t => {
  const { h } = await phase2Mount(t, () => null);
  const escape = (target, isComposing = false) => bubble(h).dispatch("keydown", { key: "Escape", target, isComposing });
  openBubble(h);
  bubbleAction(h, "open-armory"); escape(bubbleInput(h), true); includes(bubble(h).innerHTML, "data-armory-command");
  escape(bubbleInput(h)); excludes(bubble(h).innerHTML, "data-armory-command"); ok(bubbleInput(h));
  bubbleAction(h, "view-steward");
  const rule = () => bubble(h).querySelector('[data-steward-rule-input="true"]');
  rule().value = "待添加"; escape(rule()); ok(rule());
  rule().value = ""; escape(rule()); eq(bubble(h).innerHTML, "");
  openBubble(h); await flushRpc();
  const button = bubble(h).querySelector('[data-bubble-action="nav-page"]');
  escape(button, true); ok(bubbleInput(h));
  escape(button); eq(bubble(h).innerHTML, "");
});

test("CompanionUI: missing Wiki metadata defaults safely, invalid types and hostile markup remain guarded", async t => {
  const payload = phase2Wiki("概览仍在 <img onerror=x>");
  const overview = payload.docs.find(d => d.slug === "overview");
  delete overview.revision; delete overview.updatedAtMs; delete payload.hubMemory.boundaries;
  const { h } = await phase2Mount(t, a => a.endsWith("wiki:get") ? payload : null);
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "概览仍在 &lt;img onerror=x&gt;"); excludes(bubble(h).innerHTML, "<img ", 'role="alert"');
  const uiRequire = require("node:module").createRequire(path.join(REPO, "hud-ui/package.json"));
  const { outputFiles } = uiRequire("esbuild").buildSync({
    entryPoints: [path.join(REPO, "hud-ui/src/companion/wiki-panel.ts")], bundle: true, write: false, format: "cjs",
  });
  const mod = { exports: {} }; vm.runInNewContext(outputFiles[0].text, { module: mod, exports: mod.exports });
  const { normalizeWikiPayload } = mod.exports;
  const result = normalizeWikiPayload(payload);
  deep(plain(result.docs.find(d => d.slug === "overview")), { ...overview, revision: 1, updatedAtMs: 0 });
  deep(plain(result.hubMemory.boundaries), []);
  const missingCount = phase2Wiki(); delete missingCount.hubMemory.boundaryCount;
  eq(normalizeWikiPayload(missingCount).hubMemory.boundaryCount, 1);
  for (const invalid of [{ docs: {} }, { isolated: "yes" }, { hubMemory: { ...payload.hubMemory, boundaries: "bad" } }]) {
    eq(normalizeWikiPayload({ ...payload, ...invalid }), null);
  }
  deep(plain(normalizeWikiPayload({ ...payload, docs: [{ ...overview, revision: -1 }] }).docs), []);
});

// Phase 3B — Requirements-first Wiki, compile workflow, 4-color badges, raw fill/copy, and 16-command slash menu.
function phase3Wiki(overrides = {}) {
  const req = "## 真实需求规格\n- [已实现] 顶栏记忆入口\n- [进行中] Wiki 编译\n- [待拍板] 是否开放导出\n- [已推翻] 旧悬浮把手\n- [superseded] 历史方案";
  const pages = { index: "内部目录", requirements: req, overview: "## 概览架构\n核心模块", boundaries: "## 红线边界\n禁止外发", progress: "## 当前进度\nPhase 3B", log: "## 项目日志\n初始化" };
  return {
    projectKey: "p3", isolated: true, wikiDir: "/tmp/proj/.t3/wiki", riskAlert: null,
    docs: Object.entries(pages).map(([slug, bodyMd]) => ({ slug, bodyMd, title: slug, revision: 2, updatedAtMs: 200 })),
    hubMemory: { available: true, readonly: true, boundaryCount: 1, boundaries: [{ id: "b1", category: "规范", summary: "不改外部配置" }] },
    ...overrides,
  };
}

test("Phase3-1: Wiki opens on requirements by default with 5 ordered tabs; cards stay default on Memory", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); bubbleAction(h, "view-steward");
  includes(bubble(h).innerHTML, "第 1 层 · 项目战略卡", "记忆卡片", "项目 Wiki 规范", "项目日志");
  bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  const tabBtns = bubble(h).querySelectorAll('[data-bubble-action="wiki-tab"]');
  deep(tabBtns.map(el => el.getAttribute("data-wiki-slug")), ["requirements", "overview", "boundaries", "progress", "log"]);
  deep(tabBtns.map(el => el.getAttribute("aria-pressed")), ["true", "false", "false", "false", "false"]);
  includes(bubble(h).innerHTML, "需求规格", "概览架构", "红线边界", "当前进度", "项目日志", "真实需求规格", "顶栏记忆入口");
  bubbleAction(h, "wiki-mode-cards");
  bubbleAction(h, "wiki-open-log"); await flushRpc();
  const logTabs = bubble(h).querySelectorAll('[data-bubble-action="wiki-tab"]');
  eq(logTabs.find(el => el.getAttribute("data-wiki-slug") === "log")?.getAttribute("aria-pressed"), "true");
  includes(bubble(h).innerHTML, "初始化");
});

test("Phase3-2: 4-color status badges, LLM badge and strict XSS escaping in requirements", async t => {
  const evil = '<script>alert(1)</script><img src=x onerror=boom><svg onload=boom>';
  const wiki = phase3Wiki({ compiledByLlm: true, lastMode: "compile" });
  wiki.docs.find(d => d.slug === "requirements").bodyMd = "## [已实现] " + evil + "\n- [进行中] 任务\n- [待拍板] 决策\n- [已推翻] 旧规\n- [superseded] 废弃";
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? wiki : null);
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  const html = bubble(h).innerHTML;
  includes(html, "t3-comp-wiki-src-llm", "✨ LLM 深度编译",
    '<span class="t3-comp-wiki-st t3-comp-wiki-st-done">已实现</span>',
    '<span class="t3-comp-wiki-st t3-comp-wiki-st-wip">进行中</span>',
    '<span class="t3-comp-wiki-st t3-comp-wiki-st-open">待拍板</span>',
    '<span class="t3-comp-wiki-st t3-comp-wiki-st-sup">已推翻</span>',
    "&lt;script&gt;alert(1)&lt;/script&gt;", "&lt;img src=x onerror=boom&gt;", "&lt;svg onload=boom&gt;");
  eq((html.match(/t3-comp-wiki-st-sup/g) || []).length, 2, "both [已推翻] and [superseded] render superseded badge");
  excludes(html, "<script>", "<img ", "<svg ");
});

test("Phase3-3: wiki-fill-doc preserves raw Markdown, never auto-sends, protects non-empty composer and handles empty doc", async t => {
  let sent = 0;
  const rawMd = "## 规格\n- 第一条\n【给主 AI 的工程细节】\n保留原始 Markdown";
  const wiki = phase3Wiki();
  wiki.docs.find(d => d.slug === "requirements").bodyMd = rawMd;
  wiki.docs.find(d => d.slug === "progress").bodyMd = "   ";
  const { h, m } = await phase2Mount(t, a => a === "companion:wiki:get" ? wiki : null);
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => sent++; m.shell.appendChild(sendBtn);
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  bubbleAction(h, "wiki-fill-doc"); await flushRpc();
  deep(m.calls.dispatch.map(d => d.text), [rawMd]);
  eq(sent, 0);
  ok(h.toasts.some(x => x.includes("未自动发送")));
  excludes(h.toasts.join("\n"), "交接单已备好");
  m.editor.view.state.doc = makeDoc("用户正在输入草稿", false);
  bubbleAction(h, "wiki-fill-doc"); await flushRpc();
  eq(m.calls.dispatch.length, 1, "must not overwrite non-empty composer");
  deep(h.copied, [rawMd]);
  ok(h.toasts.at(-1).includes("已复制到剪贴板"));
  phase2Tab(h, "progress");
  bubbleAction(h, "wiki-fill-doc"); await flushRpc();
  eq(m.calls.dispatch.length, 1);
  ok(h.toasts.at(-1).includes("暂无可填入内容"));
});

test("Phase3-4: wiki-copy-doc copies active raw Markdown and toasts both success and failure", async t => {
  let failCopy = false;
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  const origCopy = h.ctx.copyText;
  h.ctx.copyText = async text => { if (failCopy) throw new Error("denied"); return origCopy(text); };
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  bubbleAction(h, "wiki-copy-doc"); await flushRpc();
  eq(h.copied.length, 1); includes(h.copied[0], "## 真实需求规格", "[已实现]");
  ok(h.toasts.at(-1).includes("已复制"));
  failCopy = true;
  bubbleAction(h, "wiki-copy-doc"); await flushRpc();
  ok(h.toasts.at(-1).includes("复制失败"));
});

test("Phase3-5: wiki-compile-now sends nested compile payload, prevents double click and refreshes LLM badge", async t => {
  const gate = deferred();
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return phase3Wiki({ compiledByLlm: false });
    if (a === "companion:wiki:compile") return gate.promise;
    return null;
  });
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  includes(bubble(h).innerHTML, "本地快装"); excludes(bubble(h).innerHTML, "t3-comp-wiki-src-llm");
  bubbleAction(h, "wiki-compile-now");
  const btn = bubble(h).querySelector('[data-bubble-action="wiki-compile-now"]');
  eq(btn?.disabled, true, "compile button disabled while compiling");
  bubbleAction(h, "wiki-compile-now");
  eq(rpcCalls(h, "wiki:compile").length, 1, "double click sends only one compile RPC");
  const req = rpcCalls(h, "wiki:compile")[0];
  eq(req.scope.threadId, "t1"); eq(req.projectRoot, "/tmp/proj"); eq(req.mode, "compile");
  const compiled = phase3Wiki({ compiledByLlm: true, lastMode: "compile" });
  compiled.docs.find(d => d.slug === "requirements").bodyMd = "## 编译后的规格\n- [已实现] 全新提炼";
  gate.resolve(compiled); await flushRpc();
  includes(bubble(h).innerHTML, "t3-comp-wiki-src-llm", "✨ LLM 深度编译", "编译后的规格", "全新提炼");
  eq(bubble(h).querySelector('[data-bubble-action="wiki-compile-now"]')?.disabled, false);
  ok(h.toasts.some(x => x.includes("编译")));
});

test("Phase3-6: out-of-order cross-session compile is discarded and remote session blocks compile", async t => {
  const slow = deferred();
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return phase3Wiki({ docs: [{ slug: "requirements", title: "req", bodyMd: "当前内容 " + p.scope.threadId, revision: 1, updatedAtMs: 1 }] });
    if (a === "companion:wiki:compile") return slow.promise;
    return null;
  });
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  bubbleAction(h, "wiki-compile-now"); await flushRpc();
  local(h, "t2"); await flushRpc(); ensureBubbleOpen(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  const toastsBefore = h.toasts.length;
  slow.resolve(phase3Wiki({ compiledByLlm: true, riskAlert: phase2Alert, docs: [{ slug: "requirements", title: "req", bodyMd: "旧会话污染", revision: 9, updatedAtMs: 9 }] }));
  await flushRpc();
  includes(bubble(h).innerHTML, "当前内容 t2");
  excludes(bubble(h).innerHTML, "旧会话污染", "t3-comp-wiki-src-llm", "discussion-submit");
  eq(h.toasts.length, toastsBefore);
  h.hooks.readRemoteProjection = id => fakeRemotePayload(id);
  switchContext(h, { ...remote, threadId: "r-wiki", projectRoot: "/private" }, "/private"); await flushRpc();
  ensureBubbleOpen(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  eq(bubble(h).querySelector('[data-bubble-action="wiki-compile-now"]')?.disabled, true);
  const compilesBefore = rpcCalls(h, "wiki:compile").length;
  bubbleAction(h, "wiki-compile-now"); await flushRpc();
  eq(rpcCalls(h, "wiki:compile").length, compilesBefore, "remote disabled button must not send compile RPC");
  syntheticAction(h, "wiki-compile-now"); await flushRpc();
  eq(rpcCalls(h, "wiki:compile").length, compilesBefore, "remote controller guard must not send compile RPC");
  ok(h.toasts.at(-1).includes("仅本机可用"));
});

test("Phase3-7: compile returning high-risk riskAlert syncs threadState and opens private discussion (0 composer write)", async t => {
  const { h, m } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return phase3Wiki();
    if (a === "companion:wiki:compile") return phase3Wiki({ compiledByLlm: true, riskAlert: phase2Alert });
    if (a === "companion:analyze") return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "已私聊处理风险", refs: [] } };
    return null;
  });
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  bubbleAction(h, "wiki-compile-now"); await flushRpc();
  includes(bubble(h).innerHTML, phase2Alert.boundarySummary, phase2Alert.question, "discussion-submit");
  bubbleAction(h, "discussion-submit"); await flushRpc();
  deep(rpcCalls(h, "analyze").map(p => [p.mode, p.automatic]), [["ask", false]]);
  includes(bubble(h).innerHTML, "已私聊处理风险");
  eq(m.calls.dispatch.length, 0);
});

test("Phase3-8: slash menu renders 4 groups / 17 items (incl. /scout), /wiki filters 3 skills and dispatches wiki:* intents", async t => {
  const { h } = await phase2Mount(t, a => a.endsWith(":analyze")
    ? { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "Wiki 技能完成", refs: [] } } : null);
  openBubble(h); bubbleAction(h, "open-armory");
  const groups = [...bubble(h).innerHTML.matchAll(/data-armory-group="([^"]+)"/g)].map(m => m[1]);
  deep(groups, ["weapons"]);
  eq(bubble(h).querySelectorAll("[data-armory-command]").length, 3);
  setBubbleInput(h, "/wiki");
  eq(bubble(h).querySelectorAll("[data-armory-command]").length, 0, "wiki skills hidden from 3-weapon menu");
  // Legacy /wiki-* slash commands still parse directly via ALL_SLASH_COMMANDS.
  for (const [cmd, intent] of [["/wiki-ingest", "wiki:ingest"], ["/wiki-lint", "wiki:lint"], ["/wiki-compile", "wiki:compile"]]) {
    setBubbleInput(h, cmd);
    bubbleAction(h, "bubble-ask"); await flushRpc();
    eq(rpcCalls(h, "analyze").at(-1).intent, intent);
    eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  }
});

test("Phase3-9: legacy backend without compiledByLlm or requirements degrades gracefully", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase2Wiki("旧后端概览正文") : null);
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  includes(bubble(h).innerHTML, "本地快装", "暂无内容");
  excludes(bubble(h).innerHTML, 'role="alert"', "t3-comp-wiki-src-llm");
  phase2Tab(h, "overview");
  includes(bubble(h).innerHTML, "旧后端概览正文");
});

test("Phase3-10: companion source budget remains 31 files, <=500 lines each and index.ts <=320", () => {
  const dir = path.join(REPO, "hud-ui/src/companion");
  const files = fs.readdirSync(dir).filter(f => f.endsWith(".ts")).sort();
  eq(files.length, 31);
  for (const file of files) {
    const lines = fs.readFileSync(path.join(dir, file), "utf8").split("\n").length;
    const cap = file === "index.ts" ? 320 : 500;
    ok(lines <= cap, `${file} has ${lines} lines > ${cap}`);
    assert.doesNotMatch(compSrc(file), /\bas\s+any\b|\bas\s+unknown\s+as\b|@ts-ignore|\beval\s*\(|new\s+Function\s*\(|document\.write\s*\(|\binsertAdjacentHTML\b/);
  }
});

// Phase 4 — Clean side-chat vs advice separation and 760px+ project panorama with 5 boards.
function panoHost(h) { return h.document.getElementById("t3-comp-panorama-host"); }
function panoClick(h, el, label = "pano-btn") {
  const host = panoHost(h);
  ok(host, `panorama host missing before ${label}`);
  ok(el, `panorama element missing: ${label}`);
  host.dispatch("click", { target: el, preventDefault() {}, stopPropagation() {} });
}
function panoTab(h, tab) {
  const host = panoHost(h);
  const btn = host?.querySelectorAll('[data-bubble-action="wiki-panorama-tab"]').find(el => el.getAttribute("data-pano-tab") === tab);
  panoClick(h, btn, `tab:${tab}`);
}

test("Phase4-1: default V6 studio shows single top bar, live chip and calm tray without advice card or banned badge", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  const html = bubble(h).innerHTML;
  includes(html, "t3-comp-topbar", "旁听中", "平稳", "侧聊", "架构动线", "接手与规矩", "监工循环");
  excludes(html, "discussion-submit", "t3-comp-advice-card", "t3-comp-view-badge", "t3-comp-board-bar", "t3-comp-listen-strip");
  excludes(h.styles.join("\n"), "t3-comp-view-badge");
});

test("Phase4-2: riskAlert marks chat tab with alert class and renders history before discussion", async t => {
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:thread:state") return { ...defaultRpc(a, {}), riskAlert: phase2Alert };
    if (a === "companion:chat:history") return { ok: true, turns: [{ role: "user", text: "历史对话先于探讨卡" }], total: 1 };
    return null;
  });
  await flushRpc();
  const html = bubble(h).innerHTML;
  includes(html, "has-alert", "discussion-submit", "历史对话先于探讨卡");
  ok(html.indexOf("历史对话先于探讨卡") < html.indexOf("t3-comp-discussion"), "history must appear before discussion");
  bubbleAction(h, "view-chat"); await flushRpc();
  includes(bubble(h).innerHTML, "t3-comp-subhead", "历史对话先于探讨卡");
});

test("Phase4-3: panorama opens alongside bubble, closes on Escape/mask/scope-switch/dispose with zero residue", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  ok(panoHost(h), "panorama host should mount");
  includes(bubble(h).innerHTML, "t3-comp-topbar");
  let prevented = 0, stopped = 0;
  panoHost(h).dispatch("keydown", { key: "Escape", preventDefault() { prevented++; }, stopPropagation() { stopped++; } });
  eq(panoHost(h), null, "Escape closes panorama");
  ok(prevented > 0 && stopped > 0, "Escape prevents default and stops propagation");
  includes(bubble(h).innerHTML, "t3-comp-topbar");
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  const mask = panoHost(h)?.querySelector(".t3-comp-pano-mask");
  panoClick(h, mask, "mask");
  eq(panoHost(h), null, "mask click closes panorama");
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  ok(panoHost(h));
  local(h, "t2"); await flushRpc();
  eq(panoHost(h), null, "scope switch clears panorama");
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  ok(panoHost(h));
  h.instance.dispose();
  eq(panoHost(h), null, "dispose clears panorama");
});

test("Phase4-4: arch board renders SVG, node click updates detail card, AI mode shows mermaid+JSON, and escapes XSS", async t => {
  const wiki = phase3Wiki();
  wiki.docs.find(d => d.slug === "overview").bodyMd = "## 核心入口 <script>alert(1)</script>\n入口模块说明\n## 存储引擎\n持久层状态说明";
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? wiki : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  const html1 = panoHost(h).innerHTML;
  includes(html1, "<svg", 'data-bubble-action="wiki-panorama-node"', "&lt;script&gt;alert(1)&lt;/script&gt;");
  excludes(html1, "<script>");
  const nodes = panoHost(h).querySelectorAll('[data-bubble-action="wiki-panorama-node"]');
  ok(nodes.length >= 2, "at least 2 arch nodes");
  panoClick(h, nodes[1], "second-node");
  includes(panoHost(h).innerHTML, "存储引擎", "持久层状态说明");
  const modeBtn = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-arch-mode"]');
  panoClick(h, modeBtn, "arch-mode");
  const aiHtml = panoHost(h).innerHTML;
  includes(aiHtml, "mermaid", "flowchart", "{", "nodes", "&lt;script&gt;alert(1)&lt;/script&gt;");
  excludes(aiHtml, "<script>");
});

test("Phase4-5: radar board shows KPIs, change cards, correction toggle and fill-only composer action", async t => {
  const { h, m } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  panoTab(h, "radar");
  const html = panoHost(h).innerHTML;
  includes(html, "3", "2/5", "wiki-panorama-correct-toggle");
  const toggleBtn = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-correct-toggle"]');
  panoClick(h, toggleBtn, "correct-toggle");
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const reasonBtn = panoHost(h).querySelectorAll('[data-fill-kind="correct"]')[0];
  ok(reasonBtn, "reason fill button appears");
  const reasonText = reasonBtn.getAttribute("data-reason");
  panoClick(h, reasonBtn, "correct-reason"); await flushRpc();
  ok(m.calls.dispatch.length >= 1, "composer filled");
  includes(m.calls.dispatch.at(-1).text, reasonText);
  ok(h.toasts.some(x => x.includes("已填入")), "toast indicates filled");
  eq(rpcCalls(h, "analyze").length, analyzeBefore, "fill does not trigger analyze");
});

test("Phase4-6: rules board filters red/yellow/green, expands escaped AI JSON and fills reminder", async t => {
  const wiki = phase3Wiki();
  wiki.docs.find(d => d.slug === "boundaries").bodyMd = "- [小人锁定] 禁止修改生产库 <script>x</script>\n- [待拍板] 是否允许自动重试\n- 保留中文提示文案";
  const { h, m } = await phase2Mount(t, a => a === "companion:wiki:get" ? wiki : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  panoTab(h, "rules");
  const allHtml = panoHost(h).innerHTML;
  includes(allHtml, 'data-rule-filter="red"', 'data-rule-filter="yellow"', 'data-rule-filter="green"', "禁止修改生产库");
  const redFilter = panoHost(h).querySelector('[data-rule-filter="red"]');
  panoClick(h, redFilter, "filter-red");
  const redHtml = panoHost(h).innerHTML;
  includes(redHtml, "禁止修改生产库", "t3-comp-pano-rule is-red");
  excludes(redHtml, "t3-comp-pano-rule is-yellow", "t3-comp-pano-rule is-green");
  const aiBtn = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-rule-ai"]');
  panoClick(h, aiBtn, "rule-ai");
  const aiHtml = panoHost(h).innerHTML;
  includes(aiHtml, "{", "&lt;script&gt;x&lt;/script&gt;");
  excludes(aiHtml, "<script>");
  const fillBtn = panoHost(h).querySelector('[data-fill-kind="rule"]');
  panoClick(h, fillBtn, "rule-fill"); await flushRpc();
  ok(m.calls.dispatch.length >= 1);
  includes(m.calls.dispatch.at(-1).text, "禁止修改生产库");
});

test("Phase4-7: reqs board renders progress bar, fills open/next work orders, and decide routes to clean ask side-chat", async t => {
  const { h, m } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return phase3Wiki();
    if (a === "companion:analyze") return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "拍板分析结果", refs: [] } };
    return null;
  });
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  panoTab(h, "reqs");
  const html = panoHost(h).innerHTML;
  includes(html, "t3-comp-pano-bar", "顶栏记忆入口", "是否开放导出");
  const openOrderBtn = panoHost(h).querySelector('[data-fill-kind="reqs-open"]');
  panoClick(h, openOrderBtn, "reqs-open"); await flushRpc();
  includes(m.calls.dispatch.at(-1).text, "Wiki 编译");
  const nextBtn = panoHost(h).querySelector('[data-fill-kind="req-next"]');
  panoClick(h, nextBtn, "req-next"); await flushRpc();
  ok(m.calls.dispatch.at(-1).text.includes("Wiki 编译") || m.calls.dispatch.at(-1).text.includes("是否开放导出"));
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const decideBtn = panoHost(h).querySelector('[data-fill-kind="decide"]');
  panoClick(h, decideBtn, "decide"); await flushRpc();
  eq(panoHost(h), null, "decide closes panorama");
  eq(rpcCalls(h, "analyze").length, analyzeBefore + 1);
  eq(rpcCalls(h, "analyze").at(-1).mode, "ask");
  includes(bubble(h).innerHTML, "t3-comp-subhead");
});

test("Phase4-8: accept board checks persist across reopen and accept-unchecked fills without analyze", async t => {
  const { h, m } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  panoTab(h, "accept");
  const firstCheck = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-check"]');
  ok(firstCheck, "check button exists");
  panoClick(h, firstCheck, "check-1");
  const checkedEl = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-check"]');
  eq(checkedEl.getAttribute("aria-checked"), "true");
  includes(panoHost(h).innerHTML, "已亲手点验 1");
  const closeBtn = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-close"]');
  panoClick(h, closeBtn, "close");
  eq(panoHost(h), null);
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  panoTab(h, "accept");
  eq(panoHost(h).querySelector('[data-bubble-action="wiki-panorama-check"]').getAttribute("aria-checked"), "true");
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const fillUnchecked = panoHost(h).querySelector('[data-fill-kind="accept-unchecked"]');
  panoClick(h, fillUnchecked, "accept-unchecked"); await flushRpc();
  ok(m.calls.dispatch.length >= 1);
  eq(rpcCalls(h, "analyze").length, analyzeBefore);
});

test("Phase4-9: empty Wiki renders safe fallbacks across all 5 boards and hostile Wiki escapes all 5 boards", async t => {
  const emptyWiki = { projectKey: "empty", isolated: true, wikiDir: null, riskAlert: null, docs: [], hubMemory: { available: false, readonly: true, boundaryCount: 0, boundaries: [] } };
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return emptyWiki;
    if (a === "companion:brief:get") return { ok: true, brief: null, markdown: "" };
    if (a === "companion:thread:state") return { ...defaultRpc(a, {}), workspaceSummary: null, workingState: null, lockedConstraints: [], observations: [] };
    return null;
  });
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  for (const tab of ["arch", "radar", "rules", "reqs", "accept"]) {
    panoTab(h, tab);
    ok(panoHost(h).innerHTML.length > 40, `empty ${tab} board renders fallback`);
  }
  const evil = '<script>alert(9)</script><img src=x onerror=boom>';
  const hostileWiki = phase3Wiki();
  hostileWiki.docs.find(d => d.slug === "overview").bodyMd = `## 恶意模块 ${evil}\n说明 ${evil}`;
  hostileWiki.docs.find(d => d.slug === "boundaries").bodyMd = `- [小人锁定] ${evil}`;
  hostileWiki.docs.find(d => d.slug === "requirements").bodyMd = `- [待拍板] ${evil}`;
  hostileWiki.docs.find(d => d.slug === "progress").bodyMd = `- [进行中] ${evil}`;
  const { h: h2 } = await phase2Mount(t, a => a === "companion:wiki:get" ? hostileWiki : null);
  openBubble(h2); await flushRpc();
  bubbleAction(h2, "wiki-panorama-open"); await flushRpc();
  for (const tab of ["arch", "radar", "rules", "reqs", "accept"]) {
    panoTab(h2, tab);
    const html = panoHost(h2).innerHTML;
    excludes(html, "<script", "<img ");
    includes(html, "&lt;script&gt;");
  }
});

test("Phase4-10: companion source budget stays 31 files, <=500 lines, index <=320, zero banned patterns and zero view-badge", () => {
  const dir = path.join(REPO, "hud-ui/src/companion");
  const files = fs.readdirSync(dir).filter(f => f.endsWith(".ts")).sort();
  eq(files.length, 31);
  excludes(compSrc("styles.ts"), "t3-comp-view-badge");
  for (const file of files) {
    const src = compSrc(file);
    const lines = src.split("\n").length;
    const cap = file === "index.ts" ? 320 : 500;
    ok(lines <= cap, `${file} has ${lines} lines > ${cap}`);
    assert.doesNotMatch(src, /\bas\s+any\b|\bas\s+unknown\s+as\b|@ts-ignore|\beval\s*\(|new\s+Function\s*\(|document\.write\s*\(|\binsertAdjacentHTML\b/);
    excludes(src, "t3-comp-view-badge");
  }
});

test("Phase4-11: panorama dialog does not occlude mascot via isComposerOccludedByModal, ordinary dialogs still do", async () => {
  const h = await mounted(), { hooks, document } = h;
  h.mountComposer();
  const mascotHost = () => document.getElementById("t3-comp-mascot-host");
  const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(30); };
  eq(hooks.isComposerOccludedByModal(document), false);
  await fireVisible(); ok(mascotHost()); eq(mascotHost().hidden, false);
  const pano = document.body.appendChild(document.createElement("div"));
  pano.id = "t3-comp-panorama-host";
  const dlg = pano.appendChild(document.createElement("div"));
  dlg.className = "t3-comp-pano-dialog"; dlg.setAttribute("role", "dialog");
  dlg._rect = { width: 880, height: 600, top: 10, right: 900, bottom: 610, left: 10, x: 10, y: 10 };
  eq(hooks.isComposerOccludedByModal(document), false, "#t3-comp-panorama-host dialog must be exempt from occlusion");
  await fireVisible(); eq(mascotHost().hidden, false, "mascot/bubble stays visible while panorama is open");
  pano.remove();
  eq(hooks.isComposerOccludedByModal(document), false);
  const other = document.body.appendChild(document.createElement("div"));
  other.setAttribute("role", "dialog");
  other._rect = { width: 400, height: 300, top: 10, right: 500, bottom: 310, left: 100, x: 100, y: 10 };
  eq(hooks.isComposerOccludedByModal(document), true, "ordinary role=dialog still occludes the composer");
  await fireVisible(); eq(mascotHost().hidden, true);
  other.remove();
  eq(hooks.isComposerOccludedByModal(document), false);
  await fireVisible(); eq(mascotHost().hidden, false);
});

test("Phase4-12: acceptance checks never leak across projects (reset/syncChecked clear, canonical key, cold-start guard)", async t => {
  const store = new Map();
  let gate = null, gateArmed = false;
  const { h, m } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") {
      const tid = p?.scope?.threadId;
      if (tid === "t2" && gateArmed) { gateArmed = false; return gate.promise; }
      return phase3Wiki({ projectKey: tid === "t2" ? "pk-proj-b" : "pk-proj-a" });
    }
    return null;
  });
  h.window.localStorage = {
    getItem: k => store.has(k) ? store.get(k) : null,
    setItem: (k, v) => { store.set(k, String(v)); },
    removeItem: k => { store.delete(k); },
  };
  const checkedCount = () => panoHost(h).querySelectorAll('[data-bubble-action="wiki-panorama-check"]')
    .filter(el => el.getAttribute("aria-checked") === "true").length;
  const openAccept = async () => {
    openBubble(h); await flushRpc();
    bubbleAction(h, "wiki-panorama-open"); await flushRpc();
    panoTab(h, "accept");
  };
  await openAccept();
  panoClick(h, panoHost(h).querySelector('[data-bubble-action="wiki-panorama-check"]'), "check-a1");
  eq(checkedCount(), 1, "project A first acceptance checked");
  const keyA = "t3-comp-pano-accept:pk-proj-a";
  ok(store.has(keyA), "A checks persisted under canonical projectKey");
  eq(JSON.parse(store.get(keyA)).length, 1);
  gate = deferred(); gateArmed = true;
  local(h, "t2"); await flushRpc();
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open");
  panoTab(h, "accept");
  const coldCheck = panoHost(h)?.querySelector('[data-bubble-action="wiki-panorama-check"]');
  if (coldCheck) panoClick(h, coldCheck, "cold-start-check");
  for (const k of store.keys()) eq(k, keyA, "cold start must not write under target.sig or any temporary key: " + k);
  gate.resolve(phase3Wiki({ projectKey: "pk-proj-b" })); await flushRpc();
  panoTab(h, "accept");
  eq(checkedCount(), 0, "project B must not inherit project A checks");
  ok(!store.has("t3-comp-pano-accept:pk-proj-b"), "no B storage written before any B check");
  const dispatchesBefore = m.calls.dispatch.length;
  panoClick(h, panoHost(h).querySelector('[data-fill-kind="accept-unchecked"]'), "b-unchecked-fill");
  await flushRpc();
  ok(m.calls.dispatch.length > dispatchesBefore, "B unchecked fill reaches composer");
  const filled = m.calls.dispatch.at(-1).text;
  includes(filled, "Wiki 编译");
  excludes(filled, "全部验收项都已勾选");
  local(h, "t1"); await flushRpc();
  await openAccept();
  eq(checkedCount(), 1, "project A checks restored from its own storage");
});

// ---- Phase 4.5: 860px wide split workbench, listen-strip clear pill, hero cards, Esc focus fix ----
test("Phase45-1: wide workbench default, legacy width rules preserved, and adaptive resize clamp", async t => {
  const h = await mounted(); t.after(() => h.instance.dispose());
  h.mountComposer(); openBubble(h); await sleep();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root);
  ok(root.classList.contains("is-floating"), "default opens floating");
  ok(!root.classList.contains("is-sidechat"), "default is not docked");
  ok(root.classList.contains("is-wide"), "default opens wide 860px split workbench");
  syntheticAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-sidechat") && root.classList.contains("is-wide"), "docked preserves is-wide");
  syntheticAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-floating") && root.classList.contains("is-wide"), "floating preserves is-wide");
  const css = h.styles.join("\n");
  includes(css,
    "width:392px",
    ".t3-comp-bubble.is-sidechat{position:fixed;top:52px;right:12px;bottom:14px;width:416px",
    ".t3-comp-bubble.is-floating{position:fixed;right:16px;bottom:88px;width:400px",
    ".t3-comp-bubble.is-floating.is-wide{",
    "width:min(960px,calc(100vw - 32px))",
    "bottom:162px",
    "z-index:20",
    ".t3-comp-bubble.is-sidechat.is-wide{",
    "width:min(960px,calc(100vw - 24px))",
  );
  const wideSideRule = css.match(/\.t3-comp-bubble\.is-sidechat\.is-wide\{([^}]*)\}/)?.[1] ?? "";
  includes(wideSideRule, "z-index:20");
  const handle = bubble(h).querySelector(".t3-comp-resize-handle");
  ok(handle);
  root._rect.width = 860;
  handle.dispatch("pointerdown", { clientX: 500, pointerId: 11, preventDefault() {} });
  handle.dispatch("pointermove", { clientX: 350 });
  eq(root.style.width, "1010px", "wide workbench drags smoothly above 640px");
  handle.dispatch("pointermove", { clientX: -400 });
  eq(root.style.width, "1040px", "wide workbench clamps at 1040px");
  handle.dispatch("pointerup", { pointerId: 11 });
  root._rect.width = 416;
  handle.dispatch("pointerdown", { clientX: 400, pointerId: 12, preventDefault() {} });
  handle.dispatch("pointermove", { clientX: -500 });
  eq(root.style.width, "640px", "narrow startW <= 640 still clamps at 640px");
  handle.dispatch("pointerup", { pointerId: 12 });
});

test("Phase45-2: left pane subhead has clear pill (no trash emoji) triggering chat:clear and minimal top bar", async t => {
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return phase3Wiki();
    if (a === "companion:chat:history") return { ok: true, turns: [{ role: "user", text: "待清屏历史" }], total: 1 };
    return null;
  });
  openBubble(h); await flushRpc();
  const chatHtml = bubble(h).querySelector(".t3-comp-pane-chat").innerHTML;
  const headHtml = chatHtml.slice(0, chatHtml.indexOf("t3-comp-bubble-scroll"));
  includes(headHtml, "侧边私聊", "清屏", 'data-bubble-action="chat-clear"');
  excludes(headHtml, "🗑", "t3-comp-listen-strip");
  const topHtml = bubble(h).querySelector(".t3-comp-topbar-slot").innerHTML;
  excludes(topHtml, "t3-comp-board-bar");
  const clearPill = bubble(h).querySelector(".t3-comp-pane-chat").querySelector('[data-bubble-action="chat-clear"]');
  ok(clearPill, "explicit 清屏 pill rendered");
  bubble(h).dispatch("click", { target: clearPill }); await flushRpc();
  eq(rpcCalls(h, "chat:clear").length, 1, "clear pill triggers chat:clear RPC");
});

test("Phase45-3: welcome hero shows 3 starter cards (问进度/查更好方案/查漏防偏) and hides with history", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  const chatHtml = bubble(h).querySelector(".t3-comp-pane-chat").innerHTML;
  includes(chatHtml, "t3-comp-starters", "问进度", "查更好方案", "查漏防偏",
    'data-bubble-action="starter-progress"', 'data-bubble-action="starter-scout"', 'data-bubble-action="starter-check"');
  eq((chatHtml.match(/class="t3-comp-starter /g) ?? []).length, 3, "3 starter cards in left chat");
  const { h: h2 } = await phase2Mount(t, a => a === "companion:chat:history"
    ? { ok: true, turns: [{ role: "user", text: "已有历史" }], total: 1 } : null);
  openBubble(h2); await flushRpc();
  excludes(bubble(h2).querySelector(".t3-comp-pane-chat").innerHTML, "问进度", "t3-comp-starters");
});

test("Phase45-4: Escape on panorama restores focus cleanly without dropping to BODY when original trigger is unmounted", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  const origBtn = h.document.createElement("button");
  origBtn.setAttribute("data-bubble-action", "wiki-panorama-open");
  bubble(h).appendChild(origBtn);
  bubble(h).dispatch("click", { target: origBtn }); await flushRpc();
  ok(panoHost(h), "panorama mounted");
  origBtn.remove();
  h.document.activeElement = h.document.body;
  panoHost(h).dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} });
  eq(panoHost(h), null, "panorama closed on Escape");
  ok(h.document.activeElement !== origBtn, "focus must not point at detached original trigger");
});

// ---- Phase 5: V6 wide split (pure side-chat left + independent advice & draft tray right) ----
test("Phase5-1: default opens 860px wide split with simultaneous pure chat left and independent tray right", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h).querySelector(".t3-comp-pane-tray");
  ok(root && chatPane && trayPane);
  ok(root.classList.contains("is-wide") && !root.classList.contains("is-compact"), "default is wide split, not compact");
  eq(chatPane.hidden, false); eq(trayPane.hidden, false);
  includes(chatPane.innerHTML, "侧边私聊", "清屏");
  excludes(chatPane.innerHTML, "🗑", "填入主框", "给主 AI 的草稿", "t3-comp-listen-strip");
  includes(trayPane.innerHTML, "建议与草稿", "平稳", "主会话运转平稳");
  excludes(bubble(h).innerHTML, "t3-comp-view-badge", "t3-comp-board-bar", "t3-comp-layout-seg");
  const css = h.styles.join("\n");
  includes(css, ".t3-comp-bubble.is-floating.is-wide{", "width:min(960px,calc(100vw - 32px))", "width:min(960px,calc(100vw - 24px))");
});

test("Phase5-2: multi-turn drafts live strictly in right tray; fill-only works and left clear resets tray", async t => {
  const { h, m } = await phase2Mount(t, a => {
    if (a === "companion:chat:history") {
      return {
        ok: true,
        turns: [
          { id: 1, role: "user", text: "帮我看看进度" },
          { id: 2, role: "assistant", text: "结论：只差补测试", draftPrompt: W7B_DUAL_DRAFT },
          { id: 3, role: "user", text: "还有呢？" },
          { id: 4, role: "assistant", text: "先检查边界再收尾", draftPrompt: null },
        ],
        total: 4,
      };
    }
    if (a === "companion:chat:clear") return { ok: true, cleared: 4 };
    return null;
  });
  openBubble(h); await flushRpc();
  const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h).querySelector(".t3-comp-pane-tray");
  excludes(chatPane.innerHTML, "填入主框", "给主 AI 的草稿", "t3-comp-draft-strip", "t3-comp-turn-fill-arrow", "先不管，这样就行");
  includes(chatPane.innerHTML, "帮我看看进度", "只差补测试", "先检查边界再收尾");
  includes(trayPane.innerHTML, "t3-comp-tray-card is-blue", "项待看", "给主 AI 的草稿", ">填入主框</button>", ">复制</button>", ">换个说法</button>", "让小窗默认靠右停好");
  excludes(trayPane.innerHTML, "工程细节XYZ");
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const fillBtn = trayPane.querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn, "tray fill button rendered");
  bubble(h).dispatch("click", { target: fillBtn }); await flushRpc();
  eq(m.calls.dispatch.length, 1); eq(m.calls.dispatch[0].text, "让小窗默认靠右停好");
  eq(rpcCalls(h, "analyze").length, analyzeBefore, "fill only, never sends");
  const clearBtn = chatPane.querySelector('[data-bubble-action="chat-clear"]');
  ok(clearBtn);
  bubble(h).dispatch("click", { target: clearBtn }); await flushRpc();
  eq(rpcCalls(h, "chat:clear").length, 1);
  includes(bubble(h).querySelector(".t3-comp-pane-tray").innerHTML, "平稳", "主会话运转平稳");
  excludes(bubble(h).querySelector(".t3-comp-pane-tray").innerHTML, "t3-comp-tray-card is-blue");
});

test("Phase5-3: riskAlert renders discussion-submit strictly inside right tray while left history remains visible", async t => {
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:thread:state") return { ...defaultRpc(a, {}), riskAlert: phase2Alert };
    if (a === "companion:chat:history") return { ok: true, turns: [{ id: 1, role: "user", text: "左栏完整历史消息" }, { id: 2, role: "assistant", text: "左栏回复仍清晰可见" }], total: 2 };
    return null;
  });
  await flushRpc();
  const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h).querySelector(".t3-comp-pane-tray");
  eq(chatPane.hidden, false); eq(trayPane.hidden, false);
  includes(chatPane.innerHTML, "左栏完整历史消息", "左栏回复仍清晰可见");
  excludes(chatPane.innerHTML, "discussion-submit", "t3-comp-discussion", "t3-comp-advice-card", "填入主框");
  includes(trayPane.innerHTML, "t3-comp-tray-card is-amber", "项待看", "discussion-submit", phase2Alert.boundarySummary, phase2Alert.question);
});

test("Phase5-4: V6.1 page tabs keep left chat persistent beside memory/arch/settings while preserving typed input", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  const split = bubble(h).querySelector(".t3-comp-split-body");
  const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h).querySelector(".t3-comp-pane-tray");
  const pageSlot = bubble(h).querySelector(".t3-comp-page-slot");
  const inp0 = bubbleInput(h); setBubbleInput(h, "切换布局不丢字");
  navPage(h, "memory"); await flushRpc();
  eq(split.hidden, false); eq(chatPane.hidden, false); eq(trayPane.hidden, true); eq(pageSlot.hidden, false);
  includes(pageSlot.innerHTML, "小人私有记忆", "主会话默认 0 感知");
  navPage(h, "chat"); await flushRpc();
  eq(split.hidden, false); eq(chatPane.hidden, false); eq(trayPane.hidden, false); eq(pageSlot.hidden, true);
  eq(bubbleInput(h), inp0); eq(bubbleInput(h).value, "切换布局不丢字");
});

// ---- Phase 5.5: V6 minimal single topbar, compact 20px micro pills, plain-language boards ----
test("Phase55-1: single top bar replaces board-bar, tray drops green card", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  excludes(bubble(h).innerHTML, "t3-comp-board-bar", "t3-comp-tray-card is-green", "t3-comp-tray-boards", "t3-comp-tray-cta", "打开 920px 宽屏全景台");
  includes(bubble(h).querySelector(".t3-comp-topbar-slot").innerHTML, "t3-comp-topbar", "侧聊", "架构动线", "接手与规矩", "监工循环");
});

test("Phase55-2: reqs card status badge uses align-self:flex-start and draft fill buttons use 20px/10.5px micro-pill styles", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? phase3Wiki() : null);
  openBubble(h); await flushRpc();
  const css = h.styles.join("\n");
  const lightCss = css.replace(/@media\s*\([^)]+\)\s*\{(?:[^{}]|\{[^{}]*\})*\}/g, "");
  const badgeRule = lightCss.match(/\.t3-comp-pano-rcard \.t3-comp-wiki-st\{([^}]*)\}/)?.[1] ?? "";
  includes(badgeRule, "align-self:flex-start");
  const draftPrimary = lightCss.match(/\.t3-comp-draft-card-btn\.is-primary\{([^}]*)\}/)?.[1] ?? "";
  includes(draftPrimary, "height:20px", "padding:2px 8px", "font-size:10.5px", "box-shadow:none");
  excludes(draftPrimary, "linear-gradient");
  const compactFill = lightCss.match(/\.t3-comp-pano-btn\.is-compact-fill\{([^}]*)\}/)?.[1] ?? "";
  includes(compactFill, "padding:3px 9px", "font-size:11px", "border-radius:999px");
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();
  panoTab(h, "reqs");
  includes(panoHost(h).querySelector('[data-fill-kind="reqs-open"]')?.className ?? "", "is-compact-fill");
  includes(panoHost(h).querySelector('[data-fill-kind="req-next"]')?.className ?? "", "is-compact-fill");
  panoTab(h, "rules");
  const ruleFill = panoHost(h).querySelector('[data-fill-kind="rule"]');
  if (ruleFill) includes(ruleFill.className, "is-compact-fill");
  panoTab(h, "accept");
  includes(panoHost(h).querySelector('[data-fill-kind="accept-unchecked"]')?.className ?? "", "is-compact-fill");
});

test("Phase55-3: plain-language boards strip noise, prioritize boss rules & overview modules, and keep AI source format", async t => {
  const wiki = phase3Wiki();
  wiki.docs.find(d => d.slug === "overview").bodyMd = "# 项目总览\n## 消息伴随区\n负责 **实时旁听** `companion` 与提醒\n## 可视化全景台\n让老板看懂进度";
  wiki.docs.find(d => d.slug === "boundaries").bodyMd =
    "### 老板大白话规则\n- 禁止直接覆盖主输入框 → 先检查空框再填入\n- 改动线上配置前先问老板拍板 → 等确认再执行\n- 展示中文大白话 → 默认隐藏工程缩写\n### 原始技术锁条款\n- [小人锁定] INTERNAL_MUTEX_LOCK_V9 不要在未持有 rwlock 时写 SQLite WAL";
  wiki.docs.find(d => d.slug === "requirements").bodyMd =
    "- [已实现] R1 支持 `wiki` **深度编译**\n- [进行中] #399 顶栏 `5` 大看板精简";
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? wiki : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "wiki-panorama-open"); await flushRpc();

  // Arch board: shows only business modules from overview.md (no rust/ / hud-ui/ / 分支 / 边界 / 隔离)
  const archBoss = panoHost(h).innerHTML;
  includes(archBoss, "消息伴随区", "可视化全景台", "用大白话看懂项目分几块、怎么配合");
  excludes(archBoss, "分支 / 边界 / 隔离", "rust/", "hud-ui/", "**实时旁听**", "`companion`");
  const modeBtn = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-arch-mode"]');
  panoClick(h, modeBtn, "arch-ai-mode");
  includes(panoHost(h).innerHTML, "mermaid", "flowchart", "消息伴随区", "可视化全景台");

  // Radar board: plain-language KPI labels
  panoTab(h, "radar");
  const radarHtml = panoHost(h).innerHTML;
  includes(radarHtml, "待验收改动", "并行窗口", "自动巡检", "最近改了哪里，不对点纠偏");
  excludes(radarHtml, "脏文件数", "关联会话数", "监听观察数");

  // Rules board: prioritizes ### 老板大白话规则, suppresses raw lock clauses, keeps AI JSON toggle
  panoTab(h, "rules");
  const rulesHtml = panoHost(h).innerHTML;
  includes(rulesHtml, "禁止直接覆盖主输入框", "先检查空框再填入", "t3-comp-pano-rule is-red", "t3-comp-pano-rule is-yellow", "t3-comp-pano-rule is-green", "什么绝对不能碰、什么要先问你");
  excludes(rulesHtml, "INTERNAL_MUTEX_LOCK_V9", "rwlock");
  const ruleAiBtn = panoHost(h).querySelector('[data-bubble-action="wiki-panorama-rule-ai"]');
  panoClick(h, ruleAiBtn, "rule-ai");
  includes(panoHost(h).innerHTML, "trigger", "action", "禁止直接覆盖主输入框");

  // Reqs board: strips backticks, bold, R1 / #399 prefixes
  panoTab(h, "reqs");
  const reqsHtml = panoHost(h).innerHTML;
  includes(reqsHtml, "支持 wiki 深度编译", "顶栏 5 大看板精简", "看清实现了哪些功能、还差什么");
  excludes(reqsHtml, "R1 支持", "#399 ", "`wiki`", "**深度编译**");

  // Accept board: lead line present
  panoTab(h, "accept");
  includes(panoHost(h).innerHTML, "最后亲手打勾确认");
});

// ---- V6: Minimal 7-page studio workbench, inline settings, scoutGithub, custom decision, confirmable boundaries ----
function v6Wiki(overrides = {}) {
  const base = phase3Wiki();
  return {
    ...base,
    projectScan: {
      overallCompletionPct: 78,
      scannedModulesCount: 4,
      scannedFilesCount: 30,
      scannedAtMs: 1700000001000,
      statusSummary: "核心主流程已上线",
      modules: [
        { step: "01 · 入口", name: "消息接单台", summary: "稳定接住买家消息", completionPct: 100, role: "负责连接店铺并排队处理消息", cooperation: "交给理解与拟答模块生成回复", nextStep: "保持日常巡检" },
        { step: "02 · 大脑", name: "智能理解与拟答", summary: "认清规格写出自然回复", completionPct: 80, role: "识别商品规格和买家意图", cooperation: "写完草稿交红线守门员复核", nextStep: "继续优化真人感语气" },
        { step: "03 · 守门", name: "红线守门员", summary: "遇纠纷拦截转人工", completionPct: 95, role: "拦截退款投诉和拿不准提问", cooperation: "异常沉淀到复盘台账", nextStep: "等待确认一条转人工规则" },
        { step: "04 · 巡检", name: "每日复盘台账", summary: "汇总准确率与健康度", completionPct: 40, role: "汇总每日回复表现和边界", cooperation: "异常推到右侧建议与草稿", nextStep: "补齐自动抽查报告" },
      ],
    },
    boundaries: [
      { boundaryId: "b1", level: "red", plainText: "老数据库结构一律不许改", triggerText: "触发：涉及数据库改动 → 保持表结构原样", techText: "Wave5 <script>alert(1)</script> DDL=0 schema=15", sourceKind: "locked", status: "confirmed", updatedAtMs: 1700000001000 },
      { boundaryId: "b2", level: "amber", plainText: "白天转人工前必须先安抚买家", triggerText: "触发：白天直转 → 先发安抚话术再转接", techText: "v3.0.1 <img src=x onerror=boom> 热切三标", sourceKind: "hub", status: "pending", updatedAtMs: 1700000001000 },
    ],
    ...overrides,
  };
}
const navPage = (h, page) => {
  const btn = bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === page);
  ok(btn, "missing nav-page button: " + page);
  bubble(h).dispatch("click", { target: btn });
};

test("V6-01: single 50px top bar with 6 nav pills + live chip + settings + close; kills stacked legacy chrome", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  const topSlot = bubble(h).querySelector(".t3-comp-topbar-slot");
  ok(topSlot);
  const navPages = topSlot.querySelectorAll('[data-bubble-action="nav-page"]').map(el => el.getAttribute("data-page"));
  // V11 consolidates two-tier Demo topbar to settings (⚙) in Row 1 and 4 context tabs in Row 2.
  deep(navPages, ["settings", "chat", "arch", "memory", "loop"]);
  includes(topSlot.innerHTML, "侧聊", "架构动线", "接手与规矩", "监工循环", "旁听中", "⚙", "×");
  excludes(bubble(h).innerHTML, "t3-comp-board-bar", "t3-comp-layout-seg", "t3-comp-listen-strip", "t3-comp-quick-bar", "t3-comp-model-capsule");
});

test("V6-02: non-chat pages keep left chat and composer persistent with no modelOverride and preserve typed draft on return", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  const inp = setBubbleInput(h, "切页不丢侧聊草稿");
  for (const pg of ["arch", "memory", "loop", "settings"]) {
    navPage(h, pg); await flushRpc();
    const form = bubble(h).querySelector(".t3-comp-composer");
    ok(form && form.hidden === false, `composer must stay visible on ${pg}`);
    const split = bubble(h).querySelector(".t3-comp-split-body");
    ok(split && split.hidden === false, `split body must stay visible on ${pg}`);
    const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
    ok(chatPane && chatPane.hidden === false, `left chat pane must stay visible on ${pg}`);
    eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false, `page slot must show on ${pg}`);
    eq(bubble(h).querySelector('[data-bubble-setting="modelOverride"]'), null, `no modelOverride on ${pg}`);
  }
  navPage(h, "chat"); await flushRpc();
  const form = bubble(h).querySelector(".t3-comp-composer");
  eq(form.hidden, false);
  eq(bubbleInput(h), inp);
  eq(bubbleInput(h).value, "切页不丢侧聊草稿");
});

test("V6-03: bottom composer removes modelOverride dropdown and keeps only slash, input, send", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  eq(Boolean(bubble(h).querySelector('[data-bubble-setting="modelOverride"]')), false);
  eq(Boolean(bubble(h).querySelector(".t3-comp-model-capsule")), false);
  const comp = bubble(h).querySelector(".t3-comp-composer");
  ok(comp);
  includes(comp.innerHTML, 'data-bubble-action="open-armory"', 'data-bubble-input="true"', 'data-bubble-action="bubble-ask"', "随时侧聊探讨");
});

test("V6-04: inline settings page switches backend atomically with paired model and effort", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  navPage(h, "settings"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, 'data-studio-setting="backend"', 'data-studio-setting="modelId"', 'data-studio-setting="effort"');
  const backendSel = h.document.createElement("select");
  backendSel.setAttribute("data-studio-setting", "backend");
  backendSel.value = "claude-code";
  bubble(h).dispatch("change", { target: backendSel }); await flushRpc();
  const patch = rpcCalls(h, "config:set").at(-1)?.config;
  eq(patch.backend, "claude-code");
  ok(MODELS.some(m => m.backend === "claude-code" && m.modelId === patch.modelId));
  ok(patch.effort);
  includes(slot.innerHTML, "claude-sonnet-5-5");
  excludes(slot.innerHTML, "muse-spark-1.3");
  const modelSel = h.document.createElement("select");
  modelSel.setAttribute("data-studio-setting", "modelId");
  modelSel.value = "claude-sonnet-5-5";
  bubble(h).dispatch("change", { target: modelSel }); await flushRpc();
  eq(rpcCalls(h, "config:set").at(-1).config.modelId, "claude-sonnet-5-5");
  eq(rpcCalls(h, "config:set").at(-1).config.backend, "claude-code");
  const sw = bubble(h).querySelector('[data-bubble-action="studio-toggle-autopopup"]');
  ok(sw);
  bubble(h).dispatch("click", { target: sw }); await flushRpc();
  eq(rpcCalls(h, "config:set").at(-1).config.supervision.autoPopupOnAsk, false);
  const skinBtn = bubble(h).querySelectorAll('[data-bubble-action="studio-skin-set"]').find(el => el.getAttribute("data-skin") === "claude-pixel");
  ok(skinBtn);
  bubble(h).dispatch("click", { target: skinBtn }); await flushRpc();
  eq(rpcCalls(h, "config:set").at(-1).config.skin, "claude-pixel");
});

test("V6-05: inline settings tags remain inline-flex and never stretched to block by row span rule", async t => {
  const h = await mounted(); t.after(() => h.instance.dispose());
  const css = h.styles.join("\n");
  const tagRule = css.match(/\.t3-comp-tag\{([^}]*)\}/)?.[1] ?? "";
  includes(tagRule, "display:inline-flex");
  assert.doesNotMatch(css, /\.t3-comp-set-row\s+span\s*\{[^}]*display\s*:\s*block/);
});

test("V6-06: welcome scout card sends /scout prompt with scoutGithub:true; ordinary asks omit scoutGithub", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:analyze" ? { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "方案对比", refs: [] } } : null);
  openBubble(h); await flushRpc();
  includes(bubble(h).innerHTML, "问进度", "查更好方案", "查漏防偏");
  bubbleAction(h, "starter-scout"); await flushRpc();
  const scoutCall = rpcCalls(h, "analyze").at(-1);
  eq(scoutCall.scoutGithub, true);
  eq(scoutCall.intent, "scout");
  includes(scoutCall.text, "/scout", "GitHub");
  setBubbleInput(h, "普通进度提问"); bubbleAction(h, "bubble-ask"); await flushRpc();
  const normalCall = rpcCalls(h, "analyze").at(-1);
  eq(normalCall.scoutGithub, undefined);
});

test("V6-07: slash menu renders 2-col grid with /scout and dispatches scoutGithub:true when clicked", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:analyze" ? { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "开源比对完成", refs: [] } } : null);
  openBubble(h); await flushRpc();
  bubbleAction(h, "open-armory");
  const scoutItem = bubble(h).querySelector('[data-armory-command="/scout"]');
  ok(scoutItem, "/scout item must appear in slash menu");
  bubble(h).dispatch("click", { target: scoutItem }); await flushRpc();
  const call = rpcCalls(h, "analyze").at(-1);
  eq(call.intent, "scout");
  eq(call.scoutGithub, true);
});

test("V6-08: discussion card appends custom option with inline input and submits privately with zero main composer write", async t => {
  const { h, m } = await phase2Mount(t, (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), riskAlert: phase2Alert };
    if (a.endsWith("analyze")) return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "已收到自定义决定", refs: [] } };
    return null;
  });
  await flushRpc();
  const customOpt = bubble(h).querySelectorAll('[data-bubble-action="discussion-select"]').find(el => el.getAttribute("data-discussion-id") === "custom");
  ok(customOpt, "custom option must be appended to discussion card");
  includes(bubble(h).innerHTML, 'data-discussion-id="custom">自定义</button>');
  bubble(h).dispatch("click", { target: customOpt });
  const customInp = bubble(h).querySelector('[data-discussion-custom-input="true"]');
  ok(customInp, "inline input must expand when custom selected");
  // Empty custom text must block submit
  bubbleAction(h, "discussion-submit"); await flushRpc();
  eq(rpcCalls(h, "analyze").length, 0);
  // Filled custom text submits privately with zero composer write
  customInp.value = "先只改本地配置，等我验收";
  bubble(h).dispatch("input", { target: customInp });
  bubbleAction(h, "discussion-submit"); await flushRpc();
  const ask = rpcCalls(h, "analyze").at(-1);
  eq(ask.mode, "ask"); eq(ask.automatic, false);
  includes(ask.text, "先只改本地配置，等我验收");
  eq(m.calls.dispatch.length, 0);
});

test("V6-09: draft card buttons are 20px micro-pills keeping 复制 and 填入主框 with TipTap guards", async t => {
  const { h, m } = await phase2Mount(t, a => a === "companion:chat:history"
    ? { ok: true, turns: [{ id: 1, role: "assistant", text: "建议调整", draftPrompt: W7B_DUAL_DRAFT }], total: 1 } : null);
  openBubble(h); await flushRpc();
  const css = h.styles.join("\n").replace(/@media\s*\([^)]+\)\s*\{(?:[^{}]|\{[^{}]*\})*\}/g, "");
  const btnRule = css.match(/\.t3-comp-draft-card-btn\{([^}]*)\}/)?.[1] ?? "";
  includes(btnRule, "height:20px", "padding:2px 8px", "font-size:10.5px", "border-radius:999px");
  const tray = bubble(h).querySelector(".t3-comp-pane-tray");
  includes(tray.innerHTML, ">复制</button>", ">填入主框</button>");
  const fillBtn = tray.querySelector('[data-bubble-action="history-fill-draft"]');
  bubble(h).dispatch("click", { target: fillBtn }); await flushRpc();
  eq(m.calls.dispatch.length, 1); eq(m.calls.dispatch[0].text, "让小窗默认靠右停好");
  const fake = makeFakeEditor({ text: "非空主框不能覆盖" }); m.editorEl.editor = fake.editor;
  bubble(h).dispatch("click", { target: fillBtn }); await flushRpc();
  eq(fake.calls.dispatch.length, 0);
});

test("V6-10: arch page renders projectScan completion ring, 4 module cards, detail switching, and fallback", async t => {
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return v6Wiki();
    if (a === "companion:wiki:compile") return v6Wiki({ compiledByLlm: true });
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "t3-wv-svg", "78%", "消息接单台", "智能理解与拟答", "红线守门员", "每日复盘台账", "老板 30 秒看懂");
  const nodeTarget = h.document.createElement("g");
  nodeTarget.setAttribute("data-bubble-action", "wv-select-node");
  nodeTarget.setAttribute("data-node-id", "n4");
  bubble(h).dispatch("click", { target: nodeTarget });
  includes(slot.innerHTML, "汇总每日回复表现和边界");
  const rescan = slot.querySelector('[data-bubble-action="wiki-compile-now"]');
  ok(rescan);
  bubble(h).dispatch("click", { target: rescan }); await flushRpc();
  eq(rpcCalls(h, "wiki:compile").length, 1);
});

test("V6-11: memory handoff renders progress bar, plain-language flows, and jump-to-arch control", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "t3-wv-prog", "快速接手与交接包", "已完成", "下一步", "wv-jump-flow");
});

test("V6-12: rules page confirms/obsoletes/adds boundaries via boundarySet, collapses raw tech with XSS escaping", async t => {
  const stateBoundaries = v6Wiki().boundaries.map(b => ({ ...b }));
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return v6Wiki({ boundaries: stateBoundaries });
    if (a === "companion:wiki:boundarySet") {
      if (p.op === "confirm" || p.op === "obsolete") {
        const hit = stateBoundaries.find(x => x.boundaryId === p.boundaryId);
        if (hit) hit.status = p.op === "confirm" ? "confirmed" : "obsolete";
        return { ok: true, boundary: hit, boundaries: stateBoundaries.map(x => ({ ...x })) };
      }
      if (p.op === "customAdd") {
        const added = { boundaryId: "custom-1", level: "red", plainText: p.plainText, triggerText: "老板新增硬边界", techText: "", sourceKind: "custom", status: "confirmed", updatedAtMs: Date.now() };
        stateBoundaries.unshift(added);
        return { ok: true, boundary: added, boundaries: stateBoundaries.map(x => ({ ...x })) };
      }
    }
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "已确认 1 / 2", "老数据库结构一律不许改", "对照原文");
  excludes(slot.innerHTML, "<script>", "<img src=x onerror");
  ok(slot.innerHTML.includes('class="t3-comp-b-raw"'), "raw technical record must be collapsed by default");
  const rawBtn = slot.querySelector('[data-bubble-action="studio-boundary-raw"]');
  bubble(h).dispatch("click", { target: rawBtn });
  ok(slot.innerHTML.includes('class="t3-comp-b-raw on"'));
  includes(slot.innerHTML, "&lt;script&gt;alert(1)&lt;/script&gt;");
  const confirmBtn = slot.querySelectorAll('[data-bubble-action="wiki-boundary-set"]').find(el => el.getAttribute("data-boundary-op") === "confirm" && el.getAttribute("data-boundary-id") === "b2");
  ok(confirmBtn);
  bubble(h).dispatch("click", { target: confirmBtn }); await flushRpc();
  eq(rpcCalls(h, "wiki:boundarySet").at(-1).op, "confirm");
  includes(slot.innerHTML, "已确认 2 / 2");
  const inp = slot.querySelector('[data-studio-rule-input="true"]');
  inp.value = "晚上十点后不许自动发券";
  bubble(h).dispatch("input", { target: inp });
  bubble(h).dispatch("click", { target: slot.querySelector('[data-bubble-action="wiki-boundary-add"]') }); await flushRpc();
  eq(rpcCalls(h, "wiki:boundarySet").at(-1).op, "customAdd");
  includes(slot.innerHTML, "晚上十点后不许自动发券", "已确认 3 / 3");
});

test("V6-13: remote sessions strictly disable boundarySet writes and compile RPCs", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  h.hooks.readRemoteProjection = id => fakeRemotePayload(id);
  switchContext(h, { ...remote, threadId: "r-v6", projectRoot: "/private" }, "/private"); await flushRpc();
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "只读");
  ok(slot.querySelector('[data-bubble-action="wiki-boundary-add"]').disabled);
  ok(slot.querySelector('[data-studio-rule-input="true"]').disabled);
  for (const btn of slot.querySelectorAll('[data-bubble-action="wiki-boundary-set"]')) {
    ok(btn.disabled);
    bubble(h).dispatch("click", { target: btn });
  }
  await flushRpc();
  eq(rpcCalls(h, "wiki:boundarySet").length, 0);
  navPage(h, "arch"); await flushRpc();
  ok(bubble(h).querySelector('[data-bubble-action="wiki-compile-now"]').disabled);
  eq(rpcCalls(h, "wiki:compile").length, 0);
});

test("V6-14: changes legacy compatibility route switches between KPI radar and per-project isolated acceptance checklist", async t => {
  const store = new Map();
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  h.window.localStorage = { getItem: k => store.has(k) ? store.get(k) : null, setItem: (k, v) => store.set(k, String(v)), removeItem: k => store.delete(k) };
  openBubble(h); await flushRpc();
  const legacyBtn = h.document.createElement("button"); legacyBtn.setAttribute("data-bubble-action", "nav-page"); legacyBtn.setAttribute("data-page", "changes");
  bubble(h).dispatch("click", { target: legacyBtn }); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "t3-comp-kpi-4", "待验收改动", "开发完成度", "78%");
  const accTab = slot.querySelectorAll('[data-bubble-action="studio-changes-tab"]').find(el => el.getAttribute("data-changes-tab") === "accept");
  ok(accTab);
  bubble(h).dispatch("click", { target: accTab });
  const chk = slot.querySelector('[data-bubble-action="wiki-panorama-check"]');
  ok(chk);
  bubble(h).dispatch("click", { target: chk });
  eq(slot.querySelector('[data-bubble-action="wiki-panorama-check"]').getAttribute("aria-checked"), "true");
  ok(store.size === 1 && [...store.keys()][0].startsWith("t3-comp-pano-accept:"));
});

test("V6-15: memory page shows privacy isolation badge and 2-col plain-language cards with XSS escaping", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "快速接手与交接包", "t3-wv-grid-2", "小人私有记忆");
  excludes(slot.innerHTML, "<script>", "<img src=x onerror");
});

test("V6-16: companion source budget remains 31 files, <=500 lines, index<=320, wiki-panel<=450, zero banned patterns", () => {
  const dir = path.join(REPO, "hud-ui/src/companion");
  const files = fs.readdirSync(dir).filter(f => f.endsWith(".ts")).sort();
  eq(files.length, 31);
  for (const file of files) {
    const src = compSrc(file);
    const lines = src.split("\n").length;
    const cap = file === "index.ts" ? 320 : file === "wiki-panel.ts" ? 450 : 500;
    ok(lines <= cap, `${file} has ${lines} lines > ${cap}`);
    assert.doesNotMatch(src, /\bas\s+any\b|\bas\s+unknown\s+as\b|@ts-ignore|\beval\s*\(|new\s+Function\s*\(|document\.write\s*\(|\binsertAdjacentHTML\b/);
  }
});

test("V6-17: topbar role=tablist supports ArrowRight/ArrowLeft/Home/End keyboard navigation with roving tabindex", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  const tabs = () => bubble(h).querySelectorAll('[role="tab"]');
  eq(tabs().length, 4);
  eq(tabs()[0].getAttribute("tabindex"), "0");
  eq(tabs()[1].getAttribute("tabindex"), "-1");
  bubble(h).dispatch("keydown", { key: "ArrowRight", target: tabs()[0], preventDefault() {}, stopPropagation() {} }); await flushRpc();
  eq(tabs()[1].getAttribute("aria-selected"), "true");
  eq(tabs()[1].getAttribute("tabindex"), "0");
  eq(tabs()[0].getAttribute("tabindex"), "-1");
  bubble(h).dispatch("keydown", { key: "End", target: tabs()[1], preventDefault() {}, stopPropagation() {} }); await flushRpc();
  eq(tabs()[3].getAttribute("aria-selected"), "true");
  bubble(h).dispatch("keydown", { key: "Home", target: tabs()[3], preventDefault() {}, stopPropagation() {} }); await flushRpc();
  eq(tabs()[0].getAttribute("aria-selected"), "true");
  bubble(h).dispatch("keydown", { key: "ArrowLeft", target: tabs()[0], preventDefault() {}, stopPropagation() {} }); await flushRpc();
  eq(tabs()[3].getAttribute("aria-selected"), "true");
});

test("V6-18 (R1 BLOCK-2 #1a): memory page strategy cards never render wiki-boundary-set and keep steward-dismiss-rule", async t => {
  const strategy = strategyFixture();
  const { h } = await phase2Mount(t, (a, p) => {
    if (a.includes(":strategy:")) return strategy(a, p);
    if (a === "companion:wiki:get") return v6Wiki();
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  // Expand the collapsed private memory book; strategy cards inside must never emit wiki-boundary-set.
  const toggle = slot.querySelector('[data-bubble-action="studio-raw-memory-toggle"]');
  if (toggle) { bubble(h).dispatch("click", { target: toggle }); await flushRpc(); }
  const memBody = slot.innerHTML.slice(slot.innerHTML.indexOf('class="t3-wv-mem-body"'));
  eq((memBody.match(/data-bubble-action="wiki-boundary-set"/g) || []).length, 0, "strategy cards must never emit wiki-boundary-set");
  ok(slot.querySelectorAll('[data-bubble-action="steward-dismiss-rule"]').length >= 1, "strategy cards must keep steward-dismiss-rule");
  includes(slot.innerHTML, "已生效");
});

test("V6-19 (R1 BLOCK-2 #1b): unhydrated rules page disables confirm/obsolete buttons and blocks synthetic boundarySet RPCs", async t => {
  const legacyWiki = v6Wiki(); delete legacyWiki.boundaries;
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? legacyWiki : null);
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  const btns = slot.querySelectorAll('[data-bubble-action="wiki-boundary-set"]');
  ok(btns.length > 0, "preview boundary buttons rendered");
  for (const btn of btns) {
    eq(btn.disabled, true, "unhydrated derived boundary button must be disabled");
    bubble(h).dispatch("click", { target: btn });
  }
  await flushRpc();
  const forged = h.document.createElement("button");
  forged.setAttribute("data-bubble-action", "wiki-boundary-set");
  forged.setAttribute("data-boundary-op", "confirm");
  forged.setAttribute("data-boundary-id", "rule-0");
  bubble(h).dispatch("click", { target: forged }); await flushRpc();
  eq(rpcCalls(h, "wiki:boundarySet").length, 0, "synthetic derived IDs must never call companion:wiki:boundarySet");
});

test("V6-20 (R1 BLOCK-2 #2): concurrent boundarySet during in-flight wiki:get never stalls loading or rescan button", async t => {
  const getGate = deferred(), mutGate = deferred();
  const initial = v6Wiki();
  let getCalls = 0;
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") { getCalls++; return getCalls === 2 ? getGate.promise : initial; }
    if (a === "companion:wiki:boundarySet") return mutGate.promise;
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  ok(slot.innerHTML.includes("老数据库结构一律不许改"));
  bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); syntheticAction(h, "wiki-refresh"); await flushRpc();
  eq(getCalls, 2);
  const inp = h.document.createElement("input"); inp.setAttribute("data-studio-rule-input", "true"); inp.value = "并发新增边界";
  const addBtn = h.document.createElement("button"); addBtn.setAttribute("data-bubble-action", "wiki-boundary-add");
  const wrap = h.document.createElement("div"); wrap.className = "t3-comp-page"; wrap.appendChild(inp); wrap.appendChild(addBtn);
  bubble(h).dispatch("click", { target: addBtn }); await flushRpc();
  eq(rpcCalls(h, "wiki:boundarySet").length, 1);
  const updated = [...initial.boundaries, { boundaryId: "new-1", level: "red", plainText: "并发新增边界", triggerText: "", techText: "", sourceKind: "custom", status: "confirmed", updatedAtMs: Date.now() }];
  mutGate.resolve({ ok: true, boundary: updated.at(-1), boundaries: updated }); await flushRpc();
  getGate.resolve(initial); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  const compBtn = bubble(h).querySelector('[data-bubble-action="wiki-compile-now"]');
  ok(compBtn, "rescan button must exist on arch page");
  eq(compBtn.disabled, false, "in-flight wiki:get must reset loading=false even after concurrent boundarySet");
  navPage(h, "memory"); await flushRpc();
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "并发新增边界");
});

test("V6-21 (R1 BLOCK-2 #3): failed boundarySet preserves clean data, never injects raw-ID cards, never shows success toast", async t => {
  const initial = v6Wiki();
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:wiki:get") return initial;
    if (a === "companion:wiki:boundarySet") return { ok: false, code: "INVALID_PARAMS", error: "invalid" };
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  const confirmBtn = slot.querySelectorAll('[data-bubble-action="wiki-boundary-set"]').find(el => el.getAttribute("data-boundary-op") === "confirm" && el.getAttribute("data-boundary-id") === "b2");
  ok(confirmBtn);
  const toastBefore = h.toasts.length;
  bubble(h).dispatch("click", { target: confirmBtn }); await flushRpc();
  includes(slot.innerHTML, "已确认 1 / 2");
  excludes(slot.innerHTML, "已确认 2 / 2", ">b2<", ">manual-1<");
  const newToasts = h.toasts.slice(toastBefore);
  ok(newToasts.some(m => m.includes("失败")), "must show real failure toast: " + JSON.stringify(newToasts));
  ok(!newToasts.some(m => m.includes("已确认") || m.includes("已新增") || m.includes("已更新")), "must never emit false success toast");
  // Also test malformed ok response (missing boundaries array) never mutates or fakes success.
  const { h: h2 } = await phase2Mount(t, a => a === "companion:wiki:get" ? initial : a === "companion:wiki:boundarySet" ? { ok: true } : null);
  openBubble(h2); await flushRpc();
  navPage(h2, "memory"); await flushRpc();
  const s2 = h2.document.querySelector(".t3-comp-page-slot");
  const c2 = s2.querySelectorAll('[data-bubble-action="wiki-boundary-set"]').find(el => el.getAttribute("data-boundary-op") === "confirm" && el.getAttribute("data-boundary-id") === "b2");
  const t2 = h2.toasts.length;
  bubble(h2).dispatch("click", { target: c2 }); await flushRpc();
  includes(s2.innerHTML, "已确认 1 / 2");
  ok(h2.toasts.slice(t2).some(m => m.includes("失败")));
});

test("V6-22 (R1 BLOCK-2 #4): concurrent boundarySet RPCs serialize strictly via enqueueWrite", async t => {
  const first = deferred(), second = deferred();
  const seen = [];
  const base = v6Wiki();
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return base;
    if (a === "companion:wiki:boundarySet") {
      seen.push(p.op + ":" + p.boundaryId);
      return seen.length === 1 ? first.promise : second.promise;
    }
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  const btns = slot.querySelectorAll('[data-bubble-action="wiki-boundary-set"]');
  const confirmB2 = btns.find(el => el.getAttribute("data-boundary-op") === "confirm" && el.getAttribute("data-boundary-id") === "b2");
  const obsB1 = btns.find(el => el.getAttribute("data-boundary-op") === "obsolete" && el.getAttribute("data-boundary-id") === "b1");
  ok(confirmB2 && obsB1);
  bubble(h).dispatch("click", { target: confirmB2 });
  bubble(h).dispatch("click", { target: obsB1 });
  await flushRpc();
  deep(seen, ["confirm:b2"], "second boundarySet must wait in enqueueWrite until first resolves");
  const bAfter1 = base.boundaries.map(x => x.boundaryId === "b2" ? { ...x, status: "confirmed" } : { ...x });
  first.resolve({ ok: true, boundary: bAfter1[1], boundaries: bAfter1 }); await flushRpc();
  deep(seen, ["confirm:b2", "obsolete:b1"], "second boundarySet dispatches only after first settles");
  const bAfter2 = bAfter1.map(x => x.boundaryId === "b1" ? { ...x, status: "obsolete" } : { ...x });
  second.resolve({ ok: true, boundary: bAfter2[0], boundaries: bAfter2 }); await flushRpc();
  includes(slot.innerHTML, "已确认 1 / 1");
});

// ---- V6.1B: dual-persistent workbench (always-on left side-chat + never auto-close across pages/threads + project-wide chat) ----
const v61Local = (h, projectId, threadId, projectRoot = "/tmp/" + projectId) =>
  switchContext(h, { threadId, environmentId: "local", projectId, projectRoot }, projectRoot);

test("V61-01: left side-chat, composer and slash menu stay visible on all 6 non-chat board pages", async t => {
  const { h } = await phase2Mount(t, a => a === "companion:wiki:get" ? v6Wiki() : null);
  openBubble(h); await flushRpc();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  const split = bubble(h).querySelector(".t3-comp-split-body");
  const chatPane = bubble(h).querySelector(".t3-comp-pane-chat");
  const trayPane = bubble(h).querySelector(".t3-comp-pane-tray");
  const pageSlot = bubble(h).querySelector(".t3-comp-page-slot");
  const inp = setBubbleInput(h, "切页常驻草稿");
  const expectedBoard = { arch: "项目架构与动线", memory: "快速接手与交接包", loop: "自动循环与断路器", settings: "底座" };
  for (const pg of ["arch", "memory", "loop", "settings"]) {
    navPage(h, pg); await flushRpc();
    ok(root.classList.contains("is-board-open"), `is-board-open missing on ${pg}`);
    eq(split.hidden, false, `splitBody must stay visible on ${pg}`);
    eq(chatPane.hidden, false, `left chat pane must stay visible on ${pg}`);
    eq(bubble(h).querySelector(".t3-comp-composer").hidden, false, `composer must stay visible on ${pg}`);
    eq(trayPane.hidden, true, `tray must hide on ${pg}`);
    eq(pageSlot.hidden, false, `pageSlot must show on ${pg}`);
    includes(chatPane.innerHTML, "侧边私聊", 'data-bubble-action="chat-clear"');
    excludes(chatPane.innerHTML, "t3-comp-memory-book");
    includes(pageSlot.innerHTML, expectedBoard[pg]);
    eq(bubbleInput(h), inp); eq(bubbleInput(h).value, "切页常驻草稿");
  }
  ok(split.contains(pageSlot), "pageSlot must live inside splitBody right column");
  // Slash menu works directly on a non-chat board page.
  navPage(h, "arch"); await flushRpc();
  bubbleAction(h, "open-armory");
  ok(bubble(h).querySelector('[data-armory-command="/scout"]'), "/ menu must open while on arch page");
  navPage(h, "chat"); await flushRpc();
  eq(root.classList.contains("is-board-open"), false);
  eq(trayPane.hidden, false); eq(pageSlot.hidden, true);
});

test("V61-02: switching chat -> arch -> chat preserves pending discussion card, chat history and askDraft", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:thread:state") return { ...defaultRpc(a, p), riskAlert: phase2Alert };
    if (a === "companion:chat:history") return { ok: true, turns: W7B_T1_TURNS, total: 2 };
    if (a === "companion:wiki:get") return v6Wiki();
    return null;
  });
  await flushRpc();
  const inp = setBubbleInput(h, "保留这段未发草稿");
  includes(bubble(h).querySelector(".t3-comp-pane-tray").innerHTML, "discussion-submit", phase2Alert.question);
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题", "历史答复一");
  navPage(h, "arch"); await flushRpc();
  eq(bubble(h).querySelector(".t3-comp-pane-chat").hidden, false);
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题");
  navPage(h, "chat"); await flushRpc();
  includes(bubble(h).querySelector(".t3-comp-pane-tray").innerHTML, "discussion-submit", phase2Alert.question);
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题", "历史答复一");
  eq(bubbleInput(h), inp); eq(bubbleInput(h).value, "保留这段未发草稿");
});

test("V61-03: sending side-chat while viewing arch appends reply on left and keeps arch open on right", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return v6Wiki();
    if (a === "companion:analyze") return { ok: true, analysis: { schema_version: 3, verdict: "waiting_user", decision_kind: "ask_decision", text: "架构右侧不跳转答复XYZ", refs: [] } };
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  setBubbleInput(h, "帮我看看这里");
  bubbleAction(h, "bubble-ask"); await flushRpc();
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "帮我看看这里", "架构右侧不跳转答复XYZ");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false, "right board must stay visible");
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "项目架构与动线");
  eq(bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === "arch").getAttribute("aria-selected"), "true");
  includes(bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === "chat").className, "has-alert");
});

test("V61-04: local history and clear send allThreads:true; remote sends neither", async t => {
  const { h } = await phase2Mount(t, w7bChatRpc);
  openBubble(h); await flushRpc();
  const localHist = rpcCalls(h, "chat:history").find(p => p.limit === 40);
  ok(localHist && localHist.allThreads === true, "local history must request allThreads:true");
  bubbleAction(h, "chat-clear"); await flushRpc();
  eq(rpcCalls(h, "chat:clear").at(-1)?.allThreads, true, "local clear must request allThreads:true");

  const { h: hr } = await phase2Mount(t, w7bChatRpc);
  hr.hooks.readRemoteProjection = id => fakeRemotePayload(id);
  const remoteHistBefore = rpcCalls(hr, "chat:history").length;
  switchContext(hr, { ...remote, threadId: "r-61" }, "/private"); await flushRpc();
  ensureBubbleOpen(hr); await flushRpc();
  const remoteHist = rpcCalls(hr, "chat:history").slice(remoteHistBefore);
  ok(remoteHist.length >= 1, "remote history call expected");
  ok(remoteHist.every(p => p.allThreads !== true), "remote history must omit allThreads");
  bubbleAction(hr, "chat-clear"); await flushRpc();
  eq(rpcCalls(hr, "chat:clear").length, 1);
  ok(rpcCalls(hr, "chat:clear").every(p => p.allThreads !== true), "remote clear must omit allThreads");
});

test("V61-05: switching threads within same local project keeps window open, activePage, chatTurns and askDraft", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return v6Wiki();
    if (a === "companion:chat:history") return { ok: true, turns: W7B_T1_TURNS, total: 2 };
    return null;
  });
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  const inp = setBubbleInput(h, "同项目切会话草稿");
  const histBefore = rpcCalls(h, "chat:history").length;
  v61Local(h, "proj-a", "thread-b");
  // Synchronous check right after switching thread (before async reload settles): zero close, zero flash!
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "window must stay open on same-project thread switch");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false, "activePage must stay arch");
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "项目架构与动线");
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题", "历史答复一");
  eq(bubbleInput(h), inp); eq(bubbleInput(h).value, "同项目切会话草稿");
  await flushRpc();
  ok(rpcCalls(h, "chat:history").slice(histBefore).some(p => p.threadId === "thread-b" && p.allThreads === true));
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题");
});

test("V61-06: temporary non-session page keeps window open and chat intact while blocking writes", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return v6Wiki();
    if (a === "companion:chat:history") return { ok: true, turns: W7B_T1_TURNS, total: 2 };
    return null;
  });
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const inp = setBubbleInput(h, "设置页回来还在");
  const writesBefore = rpcCalls(h, "analyze").length + rpcCalls(h, "wiki:boundarySet").length;
  h.ctx.routeKey = () => "file:///app/index.html#/settings|||/settings";
  switchContext(h, { threadId: null, environmentId: "local" }, null); await flushRpc();
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "window must NOT auto-close on non-session page");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false);
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题", "历史答复一");
  eq(bubbleInput(h), inp); eq(bubbleInput(h).value, "设置页回来还在");
  bubbleAction(h, "bubble-ask");
  const btn = bubble(h).querySelector('[data-bubble-action="wiki-boundary-set"]');
  if (btn) bubble(h).dispatch("click", { target: btn });
  await flushRpc();
  eq(rpcCalls(h, "analyze").length + rpcCalls(h, "wiki:boundarySet").length, writesBefore, "writes must fail-closed with no active scope");
  h.ctx.routeKey = () => "http://127.0.0.1:3000/threads/thread-a|||/threads/thread-a";
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"));
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题");
  eq(bubbleInput(h).value, "设置页回来还在");
});

test("V61-07: switching to different project or remote keeps window open but strictly isolates A data", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") {
      if (p.scope?.threadId === "thread-a") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "项目A独有机密Wiki" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "项目A独有状态" } });
      if (p.scope?.threadId === "thread-b") return v6Wiki({ projectKey: "proj-b", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "项目B全新Wiki" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "项目B全新状态" } });
      return v6Wiki({ projectKey: "remote-r", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "远端独立Wiki" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "远端独立状态" } });
    }
    if (a === "companion:chat:history") {
      if (p.threadId === "thread-a") return { ok: true, turns: [{ id: 1, role: "user", text: "项目A机密侧聊XYZ" }], total: 1 };
      if (p.threadId === "thread-b") return { ok: true, turns: [{ id: 2, role: "user", text: "项目B独立侧聊123" }], total: 1 };
      return { ok: true, turns: [{ id: 3, role: "user", text: "远端独立侧聊R9" }], total: 1 };
    }
    return null;
  });
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  setBubbleInput(h, "项目A草稿");
  navPage(h, "arch"); await flushRpc();
  includes(bubble(h).innerHTML, "项目A独有机密Wiki", "项目A机密侧聊XYZ");
  // Switch to different local project B.
  v61Local(h, "proj-b", "thread-b");
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "window must stay open when switching projects");
  excludes(bubble(h).innerHTML, "项目A机密侧聊XYZ", "项目A独有状态", "项目A独有机密Wiki");
  eq(bubbleInput(h).value, "");
  await flushRpc();
  includes(bubble(h).innerHTML, "项目B独立侧聊123");
  excludes(bubble(h).innerHTML, "项目A机密侧聊XYZ", "项目A独有状态");
  // Switch to remote session.
  h.hooks.readRemoteProjection = id => fakeRemotePayload(id);
  switchContext(h, { ...remote, threadId: "r-iso" }, "/private");
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "window must stay open when switching to remote");
  excludes(bubble(h).innerHTML, "项目B独立侧聊123", "项目B全新状态", "项目A机密侧聊XYZ");
  await flushRpc();
  includes(bubble(h).innerHTML, "远端独立侧聊R9");
  excludes(bubble(h).innerHTML, "项目B独立侧聊123", "项目A机密侧聊XYZ");
});

test("V61-08 (BLOCK #2): same-project thread switch and /settings roundtrip preserve hydrated wiki, selectedArchIdx, ruleDraft, and auto-rebind wiki", async t => {
  let wikiCalls = 0;
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") { wikiCalls++; return v6Wiki({ projectKey: "proj-a" }); }
    if (a === "companion:wiki:boundarySet") {
      const next = v6Wiki().boundaries.map(b => b.boundaryId === p.boundaryId ? { ...b, status: "confirmed" } : b);
      return { ok: true, boundaries: next };
    }
    return null;
  });
  h.ctx.routeKey = () => "/threads/thread-a";
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  const n4 = h.document.createElement("g"); n4.setAttribute("data-bubble-action", "wv-select-node"); n4.setAttribute("data-node-id", "n4");
  bubble(h).dispatch("click", { target: n4 });
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "汇总每日回复表现和边界");
  navPage(h, "memory"); await flushRpc();
  const rInp = bubble(h).querySelector('[data-studio-rule-input="true"]');
  ok(rInp); rInp.value = "未提交边界草稿X"; bubble(h).dispatch("input", { target: rInp });
  const callsBeforeSwitch = wikiCalls;
  // Same-project thread switch (triggers bumpEpoch).
  h.ctx.routeKey = () => "/threads/thread-b";
  v61Local(h, "proj-a", "thread-b");
  // Synchronous check: data, ruleDraft, and selected node must NOT self-reset.
  const rulesSlot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(rulesSlot.innerHTML, "老数据库结构一律不许改", "已确认 1 / 2");
  eq(rulesSlot.querySelector('[data-studio-rule-input="true"]')?.value, "未提交边界草稿X");
  await flushRpc();
  ok(wikiCalls > callsBeforeSwitch, "repaint after loadThread must auto-trigger wiki.ensureLoaded()");
  const confirmBtn = rulesSlot.querySelectorAll('[data-bubble-action="wiki-boundary-set"]').find(el => el.getAttribute("data-boundary-op") === "confirm" && el.getAttribute("data-boundary-id") === "b2");
  ok(confirmBtn && confirmBtn.disabled === false, "boundary confirm button must stay enabled and rebound on thread-b");
  bubble(h).dispatch("click", { target: confirmBtn }); await flushRpc();
  eq(rpcCalls(h, "wiki:boundarySet").at(-1)?.scope?.threadId, "thread-b");
  navPage(h, "arch"); await flushRpc();
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "汇总每日回复表现和边界");
  // Global non-session page (/settings) roundtrip.
  const callsBeforeSettings = wikiCalls;
  h.ctx.routeKey = () => "/settings";
  switchContext(h, { threadId: null, environmentId: "local", ok: true }, null); await flushRpc();
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "汇总每日回复表现和边界");
  h.ctx.routeKey = () => "/threads/thread-b";
  v61Local(h, "proj-a", "thread-b"); await flushRpc();
  ok(wikiCalls > callsBeforeSettings, "returning from /settings must auto-rebind wiki");
  includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "汇总每日回复表现和边界");
  navPage(h, "memory"); await flushRpc();
  eq(bubble(h).querySelector('[data-studio-rule-input="true"]')?.value, "未提交边界草稿X");
  const confirmBtn2 = bubble(h).querySelectorAll('[data-bubble-action="wiki-boundary-set"]').find(el => el.getAttribute("data-boundary-op") === "confirm");
  ok(confirmBtn2 && confirmBtn2.disabled === false);
});

test("V61-09 (BLOCK #3): resolveSession preserves local fiber projectId/worktreeId during host context=null transition", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:chat:history") return { ok: true, turns: W7B_T1_TURNS, total: 2 };
    if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a" });
    return null;
  });
  h.ctx.routeKey = () => "/threads/thread-a";
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  syntheticAction(h, "toggle-dock");
  navPage(h, "arch"); await flushRpc();
  const inp = setBubbleInput(h, "切线程Fiber过渡草稿");
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root.classList.contains("is-sidechat"), "docked before switch");
  // Simulate real T3 checkRoute(): clear state.context = null, fire route while local fiber still knows projectId/worktreeId.
  h.hooks.readRemoteProjection = id => id === "thread-b" ? { threadId: "thread-b", environmentId: "local", projectId: "proj-a", worktreeId: "wt-a", local: true, isLocal: true, remote: false } : null;
  h.ctx.routeKey = () => "/threads/thread-b";
  h.ctx.state.context = null; h.ctx.state.projectRoot = null;
  h.ctx.state.threadId = "thread-b"; h.ctx.currentThreadId = () => "thread-b";
  for (const fn of h.eventHandlers.route || []) fn({});
  // Step 1: immediately after Fiber-only route event, nothing may be wiped!
  ok(root.classList.contains("is-sidechat"), "docked must survive fiber route transition");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false, "activePage arch must survive");
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题");
  eq(bubbleInput(h), inp); eq(bubbleInput(h).value, "切线程Fiber过渡草稿");
  // Step 2: delayed hub:getContext arrives with matching proj-a.
  v61Local(h, "proj-a", "thread-b"); await flushRpc();
  ok(root.classList.contains("is-sidechat"), "docked must survive delayed context");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false, "activePage arch must survive delayed context");
  includes(bubble(h).querySelector(".t3-comp-pane-chat").innerHTML, "第一句历史问题");
  eq(bubbleInput(h).value, "切线程Fiber过渡草稿");
});

test("V61-10 (BLOCK #4a): switching from local project A to unsynced remote Connect session clears all A data immediately", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:chat:history") return { ok: true, turns: [{ id: 1, role: "user", text: "项目A敏感侧聊A10" }], total: 1 };
    if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "项目A机密看板" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "项目A机密看板" } });
    if (a === "companion:brief:get") return { ok: true, brief: { projectKey: "proj-a", summary: "项目A简报机密", openGaps: [], advisorNotes: [] }, markdown: "项目A简报MD" };
    return null;
  });
  h.ctx.routeKey = () => "/threads/thread-a";
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  setBubbleInput(h, "项目A敏感草稿");
  navPage(h, "arch"); await flushRpc();
  includes(bubble(h).innerHTML, "项目A敏感侧聊A10", "项目A机密看板");
  // Switch to offline/unsynced remote Connect route (remote:true, ok:false).
  h.hooks.readRemoteProjection = () => null;
  h.ctx.routeKey = () => "/_t3_env_/env-r/thread-r";
  switchContext(h, { remote: true, environmentId: "env-r", threadId: "thread-r" }, null);
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "window stays open");
  excludes(bubble(h).innerHTML, "项目A敏感侧聊A10", "项目A机密看板", "项目A简报机密");
  eq(bubbleInput(h).value, "");
  eq(h.instance.snapshot ? bubble(h).querySelector(".t3-comp-page-slot").hidden : false, true);
  await flushRpc();
  excludes(bubble(h).innerHTML, "项目A敏感侧聊A10", "项目A机密看板");
});

test("V61-11 (BLOCK #4b): switching from local project A to another project unpromoted draft clears all A data immediately", async t => {
  for (const draftRoute of ["/draft/draft-b", "/projects/proj-b/new"]) {
    const { h } = await phase2Mount(t, (a, p) => {
      if (a === "companion:chat:history") return { ok: true, turns: [{ id: 1, role: "user", text: "项目A草稿隔离测试XYZ" }], total: 1 };
      if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "项目A看板绝不泄漏" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "项目A看板绝不泄漏" } });
      return null;
    });
    h.ctx.routeKey = () => "/threads/thread-a";
    v61Local(h, "proj-a", "thread-a"); await flushRpc();
    openBubble(h); await flushRpc();
    setBubbleInput(h, "项目A未发草稿");
    navPage(h, "arch"); await flushRpc();
    includes(bubble(h).innerHTML, "项目A草稿隔离测试XYZ", "项目A看板绝不泄漏");
    h.ctx.routeKey = () => draftRoute;
    switchContext(h, null, null);
    ok(bubble(h).innerHTML.includes("t3-comp-topbar"), `window stays open on ${draftRoute}`);
    excludes(bubble(h).innerHTML, "项目A草稿隔离测试XYZ", "项目A看板绝不泄漏");
    eq(bubbleInput(h).value, "", `askDraft must clear on ${draftRoute}`);
    await flushRpc();
    excludes(bubble(h).innerHTML, "项目A草稿隔离测试XYZ", "项目A看板绝不泄漏");
  }
});

test("V61-12 (R2 BLOCK #1): real nav-page[chat] clears displayed/in-flight evidence without fake amber card while preserving pending discussion", async t => {
  // Part 1: displayed evidence on memory page clears immediately on real nav-page[chat] click (no fake amber card).
  {
    const { h } = await phase2Mount(t, a => {
      if (a === "companion:wiki:get") return v6Wiki();
      if (a === "companion:evidence:read") return { ok: true, messages: [{ messageId: "m1", role: "user", redactedText: "记忆页原话EVID_SHOW" }], truncated: false };
      return null;
    });
    openBubble(h); await flushRpc();
    navPage(h, "memory"); await flushRpc();
    { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); }
    await flushRpc();
    includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "记忆页原话EVID_SHOW");
    includes(pane(h).innerHTML, "证据原话", "记忆页原话EVID_SHOW");
    const chatTab = bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === "chat");
    ok(chatTab, "missing real nav-page[data-page=chat] tab");
    bubble(h).dispatch("click", { target: chatTab }); await flushRpc();
    const trayHtml = bubble(h).querySelector(".t3-comp-pane-tray").innerHTML;
    excludes(trayHtml, "记忆页原话EVID_SHOW", "探讨与待拍板", "t3-comp-tray-card is-amber");
    includes(trayHtml, "主会话运转平稳");
    excludes(pane(h).innerHTML, "证据原话", "记忆页原话EVID_SHOW");
  }
  // Part 2: in-flight loadEvidence dropped after real nav-page[chat] click while pending discussion card stays intact.
  {
    const evidGate = deferred();
    const { h } = await phase2Mount(t, (a, p) => {
      if (a === "companion:thread:state") return { ...defaultRpc(a, p), riskAlert: phase2Alert };
      if (a === "companion:wiki:get") return v6Wiki();
      if (a === "companion:evidence:read") return evidGate.promise;
      return null;
    });
    await flushRpc();
    includes(bubble(h).querySelector(".t3-comp-pane-tray").innerHTML, "discussion-submit", phase2Alert.question);
    navPage(h, "memory"); await flushRpc();
    { const b = h.document.createElement("button"); b.setAttribute("data-bubble-action", "evidence"); b.setAttribute("data-ref-id", "m1"); bubble(h).dispatch("click", { target: b }); }
    await flushRpc();
    eq(rpcCalls(h, "evidence:read").length, 1, "evidence:read must be in-flight");
    const chatTab = bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find(el => el.getAttribute("data-page") === "chat");
    ok(chatTab, "missing real nav-page[data-page=chat] tab");
    bubble(h).dispatch("click", { target: chatTab }); await flushRpc();
    evidGate.resolve({ ok: true, messages: [{ messageId: "m1", role: "user", redactedText: "迟到原话EVID_LATE" }], truncated: false });
    await flushRpc();
    const trayHtml = bubble(h).querySelector(".t3-comp-pane-tray").innerHTML;
    includes(trayHtml, "discussion-submit", phase2Alert.question);
    excludes(trayHtml, "迟到原话EVID_LATE");
    excludes(pane(h).innerHTML, "证据原话", "迟到原话EVID_LATE");
  }
});

test("V61-13 (R4 BLOCK #1): real host __NEW__/__ROUTE_* sentinels preserve /settings and fail-closed on /projects/<uuid>/new without illegal RPC", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:chat:history") return { ok: true, turns: [{ id: 1, role: "user", text: "设置页真实哨兵侧聊S13" }], total: 1 };
    if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "设置页真实哨兵看板W13" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "设置页真实哨兵看板W13" } });
    return null;
  });
  h.ctx.routeKey = () => "http://127.0.0.1:3000/threads/thread-a|||/threads/thread-a";
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  openBubble(h); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  setBubbleInput(h, "真实宿主哨兵草稿D13");
  includes(bubble(h).innerHTML, "设置页真实哨兵侧聊S13", "设置页真实哨兵看板W13");

  // 1) Real T3 router-context.ts on /settings: state.context=null, currentThreadId()="__NEW__", pipe-delimited routeKey.
  const callsBeforeSettings = h.calls.length;
  h.ctx.routeKey = () => "file:///app/index.html#/settings|||/settings";
  h.ctx.state.context = null; h.ctx.state.projectRoot = null;
  h.ctx.state.threadId = "__NEW__"; h.ctx.currentThreadId = () => "__NEW__";
  for (const fn of h.eventHandlers.route || []) fn({});
  await flushRpc();
  includes(bubble(h).innerHTML, "设置页真实哨兵侧聊S13", "设置页真实哨兵看板W13");
  excludes(bubble(h).innerHTML, hint);
  excludes(pane(h).innerHTML, hint);
  eq(bubbleInput(h).value, "真实宿主哨兵草稿D13");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false);
  eq(scopedCallsAfter(h, callsBeforeSettings).length, 0, "/settings must not fire any scoped RPC with __NEW__");

  // Return to thread-a before testing /projects/<uuid>/new.
  h.ctx.routeKey = () => "http://127.0.0.1:3000/threads/thread-a|||/threads/thread-a";
  v61Local(h, "proj-a", "thread-a"); await flushRpc();
  includes(bubble(h).innerHTML, "设置页真实哨兵侧聊S13", "设置页真实哨兵看板W13");

  // 2) Real T3 router-context.ts + t3-daemon on /projects/<uuid>/new: ok:true, threadId:"__NEW__".
  const callsBeforeDraft = h.calls.length;
  const projUuid = "11111111-2222-4333-8444-555555555555";
  h.ctx.routeKey = () => `http://127.0.0.1:3000/projects/${projUuid}/new|||/projects/${projUuid}/new`;
  h.ctx.state.context = { ok: true, environmentId: "local", projectId: projUuid, projectRoot: "/tmp/proj-b", threadId: "__NEW__" };
  h.ctx.state.projectRoot = "/tmp/proj-b";
  h.ctx.state.threadId = "__NEW__"; h.ctx.currentThreadId = () => "__NEW__";
  for (const fn of h.eventHandlers.route || []) fn({});
  await flushRpc();
  eq(scopedCallsAfter(h, callsBeforeDraft).filter(c => c.payload?.threadId === "__NEW__").length, 0, "must never fire RPC with threadId=__NEW__");
  excludes(bubble(h).innerHTML, "设置页真实哨兵侧聊S13", "设置页真实哨兵看板W13");
  eq(bubbleInput(h).value, "");

  // 3) Malformed /_t3_env_/ route returning __ROUTE_invalid__ must fail-closed with zero RPC.
  const callsBeforeMalformed = h.calls.length;
  h.ctx.routeKey = () => "http://127.0.0.1:3000/_t3_env_/|||/_t3_env_/";
  h.ctx.state.context = null; h.ctx.state.projectRoot = null;
  h.ctx.state.threadId = "__ROUTE_invalid__"; h.ctx.currentThreadId = () => "__ROUTE_invalid__";
  for (const fn of h.eventHandlers.route || []) fn({});
  await flushRpc();
  eq(scopedCallsAfter(h, callsBeforeMalformed).length, 0, "malformed __ROUTE_invalid__ must not fire RPC");
});

test("V61-14 (R4 BLOCK #2): strict global non-session whitelist wipes Project A on /, /project/<B>, /workspace(s)/<B>, /_chat/new, and /<envUuid>", async t => {
  const envUuid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
  const leakRoutes = [
    ["http://127.0.0.1:3000/|||__NEW__", "__NEW__"],
    ["http://127.0.0.1:3000/|||__NEW__", ""],
    ["http://127.0.0.1:3000/project/proj-b|||/project/proj-b", "__NEW__"],
    ["http://127.0.0.1:3000/project/proj-b|||/project/proj-b", ""],
    ["http://127.0.0.1:3000/workspace/ws-b|||/workspace/ws-b", "__NEW__"],
    ["http://127.0.0.1:3000/workspaces/ws-b|||/workspaces/ws-b", ""],
    ["http://127.0.0.1:3000/_chat/new|||/_chat/new", "__NEW__"],
    [`http://127.0.0.1:3000/${envUuid}|||/${envUuid}`, "__NEW__"],
    [`http://127.0.0.1:3000/${envUuid}|||/${envUuid}`, ""],
  ];
  for (const [rKey, sentinel] of leakRoutes) {
    const { h } = await phase2Mount(t, a => {
      if (a === "companion:chat:history") return { ok: true, turns: [{ id: 1, role: "user", text: "项目A隐私不许滞留L14" }], total: 1 };
      if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "项目A机密架构L14" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "项目A机密架构L14" } });
      return null;
    });
    h.ctx.routeKey = () => "http://127.0.0.1:3000/threads/thread-a|||/threads/thread-a";
    v61Local(h, "proj-a", "thread-a"); await flushRpc();
    openBubble(h); await flushRpc();
    navPage(h, "arch"); await flushRpc();
    setBubbleInput(h, "项目A敏感草稿L14");
    includes(bubble(h).innerHTML, "项目A隐私不许滞留L14", "项目A机密架构L14");
    h.ctx.routeKey = () => rKey;
    h.ctx.state.context = null; h.ctx.state.projectRoot = null;
    h.ctx.state.threadId = sentinel; h.ctx.currentThreadId = () => sentinel;
    for (const fn of h.eventHandlers.route || []) fn({});
    excludes(bubble(h).innerHTML, "项目A隐私不许滞留L14", "项目A机密架构L14");
    eq(bubbleInput(h).value, "", `askDraft must wipe on ${rKey}`);
    await flushRpc();
    excludes(bubble(h).innerHTML, "项目A隐私不许滞留L14", "项目A机密架构L14");
  }
});

// V6.2: fix real T3 0.1.17 thread-switch loss of window / side-chat / in-flight manual requests.
const v62EnvUuid = "22222222-3333-4444-8555-666666666666";
const v62Route = (envId, tid) => `t3code://app/#/${envId}/${tid}|||/${envId}/${tid}`;
const v62HostCtx = (projectId, threadId, envId = v62EnvUuid, okFlag = true) => {
  return { ok: okFlag, environmentId: envId, projectId, worktreeId: "wt-" + projectId, projectRoot: "/tmp/" + projectId, threadId };
};
const v62MountRealFiber = (h, envId, threadId, projectId, extraState = {}) => {
  let root = h.document.getElementById("root");
  if (!root) { root = h.document.body.appendChild(h.document.createElement("div")); root.id = "root"; }
  const st = { environmentId: envId, ...extraState, projection: { thread: { id: threadId, projectId }, messages: [], full: true } };
  root.__reactContainerV62 = { stateNode: { current: { memoizedState: { memoizedState: st } } } };
};
const v62FireRoute = (h, route, tid) => {
  h.ctx.routeKey = () => route;
  h.ctx.state.context = null; h.ctx.state.projectRoot = null;
  h.ctx.state.threadId = tid; h.ctx.currentThreadId = () => tid;
  for (const fn of h.eventHandlers["project-reset"] || []) fn({});
  for (const fn of h.eventHandlers.route || []) fn({});
};

test("V62-01: real T3 0.1.17 Fiber without remote/isLocal flags keeps same-project switch intact and wipes cross-project", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "真实Fiber看板A62" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "真实Fiber看板A62" } });
    if (a === "companion:chat:history") return { ok: true, turns: [{ id: 1, role: "user", text: "真实Fiber侧聊A62" }], total: 1 };
    return null;
  });
  // Establish verified local env UUID from non-remote host context.
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  openBubble(h); await flushRpc();
  syntheticAction(h, "toggle-dock");
  navPage(h, "arch"); await flushRpc();
  setBubbleInput(h, "真实Fiber草稿A62");
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root.classList.contains("is-sidechat"), "docked before switch");
  // Same-project thread-b with real T3 0.1.17 Fiber (no remote/isRemote/isLocal flags) + state.context=null.
  v62MountRealFiber(h, v62EnvUuid.toUpperCase(), "thread-b", "proj-a");
  v62FireRoute(h, v62Route(v62EnvUuid, "thread-b"), "thread-b");
  ok(root.classList.contains("is-sidechat"), "docked must survive flagless same-project Fiber");
  eq(bubble(h).querySelector(".t3-comp-page-slot").hidden, false, "arch page must survive flagless same-project Fiber");
  includes(bubble(h).innerHTML, "真实Fiber侧聊A62", "真实Fiber看板A62");
  excludes(bubble(h).innerHTML, "等待远端会话身份同步");
  eq(bubbleInput(h).value, "真实Fiber草稿A62");
  // Delayed hub:getContext arrives matching proj-a.
  switchContext(h, v62HostCtx("proj-a", "thread-b"), "/tmp/proj-a"); await flushRpc();
  includes(bubble(h).innerHTML, "真实Fiber侧聊A62", "真实Fiber看板A62");
  eq(bubbleInput(h).value, "真实Fiber草稿A62");
  // Cross-project flagless Fiber (proj-b) must immediately wipe proj-a!
  v62MountRealFiber(h, v62EnvUuid, "thread-c", "proj-b");
  v62FireRoute(h, v62Route(v62EnvUuid, "thread-c"), "thread-c");
  excludes(bubble(h).innerHTML, "真实Fiber侧聊A62", "真实Fiber看板A62");
  eq(bubbleInput(h).value, "");
  // Flagged remote Fiber claiming same UUID must still fail-closed!
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  setBubbleInput(h, "远端标志拦截A62");
  v62MountRealFiber(h, v62EnvUuid, "thread-r", "proj-a", { remote: true });
  v62FireRoute(h, v62Route(v62EnvUuid, "thread-r"), "thread-r");
  excludes(bubble(h).innerHTML, "真实Fiber侧聊A62", "真实Fiber看板A62");
  eq(bubbleInput(h).value, "");
});

test("V62-02: local_context_pending keeps same-project state when context=null and fiber=null; remote/ok:false/cold-start stay fail-closed", async t => {
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:wiki:get") return v6Wiki({ projectKey: "proj-a", docs: v6Wiki().docs.map(d => d.slug === "overview" ? { ...d, bodyMd: "过渡帧看板A62" } : d), projectScan: { ...v6Wiki().projectScan, statusSummary: "过渡帧看板A62" } });
    if (a === "companion:chat:history") {
      if (p.threadId === "thread-b" || p.threadId === "thread-a") return { ok: true, turns: [{ id: 1, role: "user", text: "过渡帧侧聊A62" }], total: 1 };
      return { ok: true, turns: [{ id: 2, role: "user", text: "项目B独立P62" }], total: 1 };
    }
    return null;
  });
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  openBubble(h); await flushRpc();
  navPage(h, "arch"); await flushRpc();
  setBubbleInput(h, "过渡帧草稿A62");
  // Drop context to null with NO fiber yet on same known local env UUID.
  const callsBefore = h.calls.length;
  v62FireRoute(h, v62Route(v62EnvUuid, "thread-b"), "thread-b");
  await flushRpc();
  eq(scopedCallsAfter(h, callsBefore).length, 0, "local_context_pending must emit zero RPCs");
  includes(bubble(h).innerHTML, "过渡帧侧聊A62", "过渡帧看板A62");
  excludes(bubble(h).innerHTML, "等待远端会话身份同步", "remote_scope_incomplete");
  excludes(pane(h).innerHTML, "等待远端会话身份同步");
  eq(bubbleInput(h).value, "过渡帧草稿A62");
  // Delayed context confirms same proj-a -> keeps everything!
  switchContext(h, v62HostCtx("proj-a", "thread-b"), "/tmp/proj-a"); await flushRpc();
  includes(bubble(h).innerHTML, "过渡帧侧聊A62", "过渡帧看板A62");
  eq(bubbleInput(h).value, "过渡帧草稿A62");
  // Another pending transition followed by different project context -> immediate wipe!
  v62FireRoute(h, v62Route(v62EnvUuid, "thread-x"), "thread-x");
  includes(bubble(h).innerHTML, "过渡帧侧聊A62");
  switchContext(h, v62HostCtx("proj-b", "thread-x"), "/tmp/proj-b");
  excludes(bubble(h).innerHTML, "过渡帧侧聊A62", "过渡帧看板A62");
  eq(bubbleInput(h).value, "");
  // Return to proj-a, then test context.ok === false -> fail-closed wipe!
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  setBubbleInput(h, "错误上下文必清A62");
  v62MountRealFiber(h, v62EnvUuid, "thread-err", "proj-a");
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-err");
  switchContext(h, { ok: false, environmentId: v62EnvUuid, projectId: "proj-a", threadId: "thread-err" }, null);
  excludes(bubble(h).innerHTML, "过渡帧侧聊A62");
  eq(bubbleInput(h).value, "");
  // Return to proj-a, then mismatched remote env UUID -> fail-closed wipe!
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  setBubbleInput(h, "远端UUID必清A62");
  const remoteEnv = "99999999-8888-4777-8666-555555555555";
  v62FireRoute(h, v62Route(remoteEnv, "thread-r"), "thread-r");
  excludes(bubble(h).innerHTML, "过渡帧侧聊A62");
  eq(bubbleInput(h).value, "");
  // Cold start without knownLocalEnvId stays fail-closed.
  const hc = createHarness();
  hc.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-cold");
  hc.ctx.state.context = null; hc.ctx.state.threadId = "thread-cold"; hc.ctx.currentThreadId = () => "thread-cold";
  v62MountRealFiber(hc, v62EnvUuid, "thread-cold", "proj-a");
  await mountPlugin(hc);
  eq(scopedCallsAfter(hc, 0).length, 0);
  includes(pane(hc).innerHTML, "等待远端会话身份同步");
});

test("V62-03: in-flight manual side-chat shows optimistic question above loading, survives same-project switch & /settings without cancel, cancels originScope on cancel/clear", async t => {
  // Part A: survive same-project switch + /settings, optimistic user turn above loading, reply fills in.
  {
    const gate = deferred();
    const { h } = await phase2Mount(t, (a, p) => {
      if (a === "companion:analyze") return gate.promise;
      if (a === "companion:chat:history") return { ok: true, turns: [], total: 0 };
      return null;
    });
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    const cancelsBefore = rpcCalls(h, "cancel").length;
    const starter = bubble(h).querySelector('[data-bubble-action="starter-progress"]');
    ok(starter, "starter-progress button missing");
    bubble(h).dispatch("click", { target: starter }); await flushRpc();
    const html1 = bubble(h).innerHTML;
    includes(html1, "团队现在忙到哪一步了？有没有跑偏", "t3-comp-bubble-loading", "bubble-cancel");
    ok(html1.indexOf("团队现在忙到哪一步了？有没有跑偏") < html1.indexOf("t3-comp-bubble-loading"), "optimistic question must appear above loading spinner");
    // Switch to same-project thread-b (with context=null then delayed context).
    v62MountRealFiber(h, v62EnvUuid, "thread-b", "proj-a");
    v62FireRoute(h, v62Route(v62EnvUuid, "thread-b"), "thread-b");
    switchContext(h, v62HostCtx("proj-a", "thread-b"), "/tmp/proj-a"); await flushRpc();
    eq(rpcCalls(h, "cancel").length, cancelsBefore, "same-project switch must NOT send companion:cancel for manual chat");
    includes(bubble(h).innerHTML, "团队现在忙到哪一步了？有没有跑偏", "t3-comp-bubble-loading", "bubble-cancel");
    // Visit /settings and return before reply completes.
    h.ctx.routeKey = () => "file:///app/index.html#/settings|||/settings";
    switchContext(h, { threadId: null, environmentId: "local", ok: true }, null); await flushRpc();
    eq(rpcCalls(h, "cancel").length, cancelsBefore, "/settings must NOT send companion:cancel for manual chat");
    includes(bubble(h).innerHTML, "团队现在忙到哪一步了？有没有跑偏", "t3-comp-bubble-loading");
    // Resolve while on /settings -> reply fills right into left side-chat!
    gate.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "跨会话续接回复V62OK", refs: [] } });
    await flushRpc();
    includes(bubble(h).innerHTML, "团队现在忙到哪一步了？有没有跑偏", "跨会话续接回复V62OK");
    excludes(bubble(h).innerHTML, "t3-comp-bubble-loading", "bubble-cancel");
  }
  // Part B: clicking bubble-cancel after switching to thread-b sends companion:cancel with originScope (thread-a).
  {
    const gate = deferred();
    const { h } = await phase2Mount(t, a => a === "companion:analyze" ? gate.promise : null);
    t.after(() => gate.resolve({}));
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    submitBubble(h, setBubbleInput(h, "跨线程取消我62")); await flushRpc();
    v62MountRealFiber(h, v62EnvUuid, "thread-b", "proj-a");
    v62FireRoute(h, v62Route(v62EnvUuid, "thread-b"), "thread-b");
    switchContext(h, v62HostCtx("proj-a", "thread-b"), "/tmp/proj-a"); await flushRpc();
    const cancelsBefore = rpcCalls(h, "cancel").length;
    bubbleAction(h, "bubble-cancel"); await flushRpc();
    const cancels = rpcCalls(h, "cancel").slice(cancelsBefore);
    eq(cancels.length, 1, "bubble-cancel must send exactly one cancel");
    eq(cancels[0].threadId, "thread-a", "cancel must target originScope thread-a");
    excludes(bubble(h).innerHTML, "跨线程取消我62", "t3-comp-bubble-loading");
  }
  // Part C: clicking chat-clear after switching to thread-b sends companion:cancel with originScope (thread-a).
  {
    const gate = deferred();
    const { h } = await phase2Mount(t, a => a === "companion:analyze" ? gate.promise : null);
    t.after(() => gate.resolve({}));
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    submitBubble(h, setBubbleInput(h, "清屏取消我62")); await flushRpc();
    v62MountRealFiber(h, v62EnvUuid, "thread-b", "proj-a");
    v62FireRoute(h, v62Route(v62EnvUuid, "thread-b"), "thread-b");
    switchContext(h, v62HostCtx("proj-a", "thread-b"), "/tmp/proj-a"); await flushRpc();
    const cancelsBefore = rpcCalls(h, "cancel").length;
    bubbleAction(h, "chat-clear"); await flushRpc();
    const cancels = rpcCalls(h, "cancel").slice(cancelsBefore);
    ok(cancels.some(c => c.threadId === "thread-a"), "chat-clear must cancel originScope thread-a");
    excludes(bubble(h).innerHTML, "清屏取消我62", "t3-comp-bubble-loading");
  }
});

test("V62-04: in-flight manual chat isolates Project B without cancel; returning to A restores loading or loads SQLite history", async t => {
  // Case A: return to Project A while still in-flight -> restores question + loading, then fills reply.
  {
    const gate = deferred();
    const { h } = await phase2Mount(t, (a, p) => {
      if (a === "companion:analyze") return gate.promise;
      if (a === "companion:chat:history") {
        if (p.projectId === "proj-b") return { ok: true, turns: [{ id: 10, role: "user", text: "项目B独立记录62" }], total: 1 };
        return { ok: true, turns: [], total: 0 };
      }
      return null;
    });
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    submitBubble(h, setBubbleInput(h, "项目A在途提问62")); await flushRpc();
    includes(bubble(h).innerHTML, "项目A在途提问62", "t3-comp-bubble-loading");
    const cancelsBefore = rpcCalls(h, "cancel").length;
    // Switch to Project B -> immediate wipe, ZERO cancel!
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-b");
    switchContext(h, v62HostCtx("proj-b", "thread-b"), "/tmp/proj-b"); await flushRpc();
    eq(rpcCalls(h, "cancel").length, cancelsBefore, "switching to Project B must NOT cancel Project A manual chat");
    excludes(bubble(h).innerHTML, "项目A在途提问62", "t3-comp-bubble-loading", "bubble-cancel");
    includes(bubble(h).innerHTML, "项目B独立记录62");
    // Switch back to Project A while still running -> question + loading restored!
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    includes(bubble(h).innerHTML, "项目A在途提问62", "t3-comp-bubble-loading", "bubble-cancel");
    gate.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "切回项目A后回填62", refs: [] } });
    await flushRpc();
    includes(bubble(h).innerHTML, "项目A在途提问62", "切回项目A后回填62");
    excludes(bubble(h).innerHTML, "t3-comp-bubble-loading");
  }
  // Case B: Project A finishes while viewing Project B -> B untouched, returning to A loads SQLite history.
  {
    const gate = deferred();
    let savedToA = false;
    const { h } = await phase2Mount(t, (a, p) => {
      if (a === "companion:analyze") return gate.promise;
      if (a === "companion:chat:history") {
        if (p.projectId === "proj-b") return { ok: true, turns: [{ id: 10, role: "user", text: "项目B纯净62" }], total: 1 };
        return { ok: true, turns: savedToA ? [{ id: 21, role: "user", text: "项目A已落盘问62" }, { id: 22, role: "assistant", text: "项目A已落盘答62" }] : [], total: savedToA ? 2 : 0 };
      }
      return null;
    });
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    submitBubble(h, setBubbleInput(h, "项目A后台完成62")); await flushRpc();
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-b");
    switchContext(h, v62HostCtx("proj-b", "thread-b"), "/tmp/proj-b"); await flushRpc();
    savedToA = true;
    gate.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "绝对不能漏到B62", refs: [] } });
    await flushRpc();
    includes(bubble(h).innerHTML, "项目B纯净62");
    excludes(bubble(h).innerHTML, "项目A后台完成62", "绝对不能漏到B62");
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    includes(bubble(h).innerHTML, "项目A已落盘问62", "项目A已落盘答62");
    excludes(bubble(h).innerHTML, "t3-comp-bubble-loading");
  }
});

test("V62-05: mascot-anchor keeps open bubble host visible when composer shell disappears on /settings while hiding mascot button & pill", async t => {
  const h = await mounted();
  const m = h.mountComposer();
  const host = h.document.getElementById("t3-comp-mascot-host");
  const mascotBtn = host.querySelector(".t3-comp-mascot-btn");
  const pill = host.querySelector(".t3-comp-micro-pill");
  const fireVisible = async () => { for (const fn of h.eventHandlers.visible || []) fn({}); await sleep(20); };
  await fireVisible();
  eq(host.hidden, false);
  eq(mascotBtn.hidden, false);
  // Open floating bubble, then remove composer shell (like /settings or 1-frame React remount).
  openBubble(h); await flushRpc();
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "bubble opened");
  m.shell.remove();
  await fireVisible();
  eq(host.hidden, false, "host must stay visible when bubble is open without composer shell");
  eq(mascotBtn.hidden, true, "mascot button must hide without composer shell");
  eq(pill.hidden, true, "micro pill must hide without composer shell");
  ok(bubble(h).innerHTML.includes("t3-comp-topbar"), "bubble markup remains intact on /settings");
  // Modal occlusion must still hide the entire host even when bubble is open.
  const dlg = h.document.body.appendChild(h.document.createElement("div"));
  dlg.setAttribute("role", "dialog");
  dlg._rect = { width: 400, height: 300, top: 10, right: 500, bottom: 310, left: 100, x: 100, y: 10 };
  await fireVisible();
  eq(host.hidden, true, "modal occlusion still hides host");
  dlg.remove();
  // Return to a chat route with a composer shell -> mascot button restores.
  h.mountComposer();
  await fireVisible();
  eq(host.hidden, false);
  eq(mascotBtn.hidden, false, "mascot button restores when composer shell returns");
  // Closing the bubble and removing shell hides the host again.
  bubbleAction(h, "close"); await flushRpc();
  for (const el of h.document.querySelectorAll('[data-slot="composer-shell"]')) el.remove();
  await fireVisible();
  eq(host.hidden, true, "closed bubble with no composer shell hides host");
  h.instance.dispose();
});

test("V62-06 (R2 BLOCK #1): same-thread loading chat-clear emits companion:cancel and blocks late writeback", async t => {
  const gate = deferred();
  const { h } = await phase2Mount(t, a => a === "companion:analyze" ? gate.promise : null);
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  openBubble(h); await flushRpc();
  submitBubble(h, setBubbleInput(h, "同线程清屏取消62")); await flushRpc();
  includes(bubble(h).innerHTML, "同线程清屏取消62", "t3-comp-bubble-loading");
  const cancelsBefore = rpcCalls(h, "cancel").length;
  bubbleAction(h, "chat-clear"); await flushRpc();
  const cancels = rpcCalls(h, "cancel").slice(cancelsBefore);
  ok(cancels.length >= 1, "same-thread chat-clear must emit companion:cancel");
  eq(cancels[0].threadId, "thread-a");
  ok(rpcCalls(h, "chat:clear").length >= 1, "chat:clear must still run");
  gate.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "清屏后死灰复燃回复62", refs: [] } });
  await flushRpc();
  excludes(bubble(h).innerHTML, "清屏后死灰复燃回复62", "同线程清屏取消62", "t3-comp-bubble-loading");
});

test("V62-07 (R2 BLOCK #2): settled cancelled p1 never clears manualBusy/loadingText of subsequent p2 or advisor", async t => {
  // Part A: p1 cancelled -> p2 started -> p1 settles -> p2 keeps loading/optimistic bubble intact.
  {
    let n = 0;
    const g1 = deferred(), g2 = deferred();
    const { h } = await phase2Mount(t, a => a === "companion:analyze" ? (++n === 1 ? g1.promise : g2.promise) : null);
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    submitBubble(h, setBubbleInput(h, "旧请求P1")); await flushRpc();
    bubbleAction(h, "bubble-cancel"); await flushRpc();
    submitBubble(h, setBubbleInput(h, "新请求P2")); await flushRpc();
    includes(bubble(h).innerHTML, "新请求P2", "t3-comp-bubble-loading", "bubble-cancel");
    g1.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "迟到P1回复", refs: [] } });
    await flushRpc();
    includes(bubble(h).innerHTML, "新请求P2", "t3-comp-bubble-loading", "bubble-cancel");
    excludes(bubble(h).innerHTML, "迟到P1回复");
    g2.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "正常P2回复", refs: [] } });
    await flushRpc();
    includes(bubble(h).innerHTML, "新请求P2", "正常P2回复");
    excludes(bubble(h).innerHTML, "t3-comp-bubble-loading");
  }
  // Part B: p1 cancelled -> runAdvisor started -> p1 settles -> advisor keeps loadingText/busy intact.
  {
    const g1 = deferred(), advGate = deferred();
    const { h } = await phase2Mount(t, a => {
      if (a === "companion:analyze") return g1.promise;
      if (a === "companion:advisor:run") return advGate.promise;
      return null;
    });
    h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
    switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
    openBubble(h); await flushRpc();
    submitBubble(h, setBubbleInput(h, "旧侧聊P1")); await flushRpc();
    bubbleAction(h, "bubble-cancel"); await flushRpc();
    syntheticAction(h, "quick-advisor"); await flushRpc();
    includes(bubble(h).innerHTML, "t3-comp-bubble-loading", "外援", "bubble-cancel");
    g1.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "迟到侧聊P1", refs: [] } });
    await flushRpc();
    includes(bubble(h).innerHTML, "t3-comp-bubble-loading", "外援", "bubble-cancel");
    excludes(bubble(h).innerHTML, "迟到侧聊P1");
    advGate.resolve({ ok: true, advice: { summary: "外援建议成功62", driftDetected: false, memoryHygieneNeeded: false, nextSuggestion: "继续推进62", draftPrompt: null } });
    await flushRpc();
    includes(bubble(h).innerHTML, "继续推进62");
    excludes(bubble(h).innerHTML, "t3-comp-bubble-loading");
  }
});

test("V62-08 (R2 BLOCK #3): surviveSameProject reply increments chatGeneration so stale concurrent chat:history cannot erase it", async t => {
  const analyzeGate = deferred(), staleHistGate = deferred();
  let holdNextHist = false;
  const { h } = await phase2Mount(t, (a, p) => {
    if (a === "companion:analyze") return analyzeGate.promise;
    if (a === "companion:chat:history") {
      if (p.threadId === "thread-b" && holdNextHist) { holdNextHist = false; return staleHistGate.promise; }
      return { ok: true, turns: [{ id: 1, role: "user", text: "历史问62" }, { id: 2, role: "assistant", text: "历史答62" }], total: 2 };
    }
    return null;
  });
  h.ctx.routeKey = () => v62Route(v62EnvUuid, "thread-a");
  switchContext(h, v62HostCtx("proj-a", "thread-a"), "/tmp/proj-a"); await flushRpc();
  openBubble(h); await flushRpc();
  submitBubble(h, setBubbleInput(h, "跨线程先回填62")); await flushRpc();
  // Switch to same-project thread-b with a delayed chat:history response.
  holdNextHist = true;
  v62MountRealFiber(h, v62EnvUuid, "thread-b", "proj-a");
  v62FireRoute(h, v62Route(v62EnvUuid, "thread-b"), "thread-b");
  switchContext(h, v62HostCtx("proj-a", "thread-b"), "/tmp/proj-a"); await flushRpc();
  // Analyze from thread-a finishes FIRST, filling the reply into state.chatTurns.
  analyzeGate.resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "绝不能被旧历史擦除的新回复62", refs: [] } });
  await flushRpc();
  includes(bubble(h).innerHTML, "跨线程先回填62", "绝不能被旧历史擦除的新回复62");
  // Stale concurrent chat:history from thread-b resolves AFTERWARD -> must NOT erase the reply!
  staleHistGate.resolve({ ok: true, turns: [{ id: 1, role: "user", text: "历史问62" }, { id: 2, role: "assistant", text: "历史答62" }], total: 2 });
  await flushRpc();
  includes(bubble(h).innerHTML, "跨线程先回填62", "绝不能被旧历史擦除的新回复62");
});

test("V63-01: CLI_NOT_FOUND renders backend-switch guidance in zh/en without unreachable fallback or raw error leak", async () => {
  const rpc = (a, p) => a.endsWith(":analyze")
    ? { ok: false, code: "CLI_NOT_FOUND", error: "raw-muse-missing" }
    : defaultRpc(a, p);
  const hZh = await mounted(rpc);
  hZh.mountComposer(); openBubble(hZh); await sleep(); click(hZh, "analyze"); await sleep();
  includes(bubble(hZh).innerHTML, "本机未安装当前选中的底座 CLI，请点右上角 ⚙ 设置切换已安装的底座（Muse Code / Claude Code / Codex）。");
  excludes(bubble(hZh).innerHTML, "暂时连不上", "raw-muse-missing");
  hZh.instance.dispose();

  const hEn = createHarness({ rpcHandler: rpc });
  hEn.ctx.tr = (_zh, en) => en;
  hEn.instance = await mountPlugin(hEn);
  hEn.mountComposer(); openBubble(hEn); await sleep(); click(hEn, "analyze"); await sleep();
  includes(bubble(hEn).innerHTML, "The selected backend CLI is not installed on this machine. Open ⚙ Settings to switch to an installed backend (Muse Code / Claude Code / Codex).");
  excludes(bubble(hEn).innerHTML, "unreachable", "raw-muse-missing");
  hEn.instance.dispose();
});

test("V63-02: supervise:start auto-retry uses bounded 5s->15s->30s backoff, stops after 3 retries, and resets on scope switch/visible/success/manual toggle", async () => {
  let starts = 0, returnOkNotSupervising = false;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("supervise:start")) {
      starts++;
      return returnOkNotSupervising ? { ok: true, supervising: false } : { ok: false, code: "COMPANION_UNAVAILABLE" };
    }
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: false, muted: false };
    return defaultRpc(a, p);
  } });
  const timers = new Map(); let timerSeq = 0;
  h.ctx.later = (fn, delay) => { const id = ++timerSeq; timers.set(id, { fn, delay }); return id; };
  h.ctx.cancelTimer = (id) => { timers.delete(id); };
  const retryTimers = () => [...timers.values()].filter((t) => [5000, 15000, 30000].includes(t.delay));
  const fireRetry = async (expectedStarts, expectedDelays, label) => {
    const entry = [...timers.entries()].find(([, t]) => [5000, 15000, 30000].includes(t.delay));
    ok(entry, `${label}: retry timer must exist`);
    timers.delete(entry[0]);
    entry[1].fn(); await sleep(60);
    eq(starts, expectedStarts, label);
    deep(retryTimers().map((t) => t.delay), expectedDelays, label);
  };
  h.mountComposer();
  h.instance = await mountPlugin(h); await sleep(60);
  eq(starts, 1);
  deep(retryTimers().map((t) => t.delay), [5000], "1st failure schedules 5000ms");
  await fireRetry(2, [15000], "2nd failure schedules 15000ms");
  await fireRetry(3, [30000], "3rd failure schedules 30000ms");
  await fireRetry(4, [], "4th failure stops auto-retry");
  click(h, "refresh"); await sleep(60);
  eq(starts, 4, "exhausted scope must stay stopped on refresh");
  deep(retryTimers(), [], "exhausted scope must schedule no retry timer on refresh");
  // Scope switch resets counter -> t2 starts fresh at 5000ms
  local(h, "t2"); await sleep(60);
  eq(starts, 5, "scope switch resets retry count");
  deep(retryTimers().map((t) => t.delay), [5000], "t2 1st failure schedules 5000ms");
  await fireRetry(6, [15000], "t2 2nd failure schedules 15000ms");
  await fireRetry(7, [30000], "t2 3rd failure schedules 30000ms");
  await fireRetry(8, [], "t2 4th failure stops auto-retry");
  // Visible wake resets counter -> resumes with 5000ms backoff
  h.document.hidden = false;
  for (const fn of h.eventHandlers.visible || []) fn({});
  await sleep(60);
  eq(starts, 9, "visible wake resets retry count");
  deep(retryTimers().map((t) => t.delay), [5000], "post-visible failure starts at 5000ms");
  // Successful RPC clears failure count without scope switch/visible -> subsequent failure on same scope starts at 5000ms (not 15000ms)
  returnOkNotSupervising = true;
  await fireRetry(10, [], "success clears pending retry");
  returnOkNotSupervising = false;
  h.ctx.routeKey = () => "/t2?after-ok=1";
  click(h, "refresh"); await sleep(60);
  eq(starts, 11, "failure after success retries on new scopeEventKey");
  deep(retryTimers().map((t) => t.delay), [5000], "failure after success resets backoff to 5000ms");
  // Manual toggle cancels pending retry timer
  click(h, "supervise-start"); await sleep(60);
  eq(starts, 12, "manual supervise-start fires directly");
  deep(retryTimers(), [], "manual supervise-start cancels pending auto-retry");
  h.instance.dispose();
});

const v63RemoteEnv = "33333333-4444-4555-8666-777777777777";
const v63BindRoute = (h, tid) => {
  h.ctx.state.context = null;
  h.ctx.state.threadId = tid;
  h.ctx.currentThreadId = () => tid;
  h.ctx.routeKey = () => `/_t3_env_/${v63RemoteEnv}/${tid}`;
};
const v63MountFiber = (h, proj, extraState = {}) => {
  let root = h.document.getElementById("root");
  if (!root) { root = h.document.body.appendChild(h.document.createElement("div")); root.id = "root"; }
  root.__reactContainerV63 = { stateNode: { current: { memoizedState: { memoizedState: { environmentId: v63RemoteEnv, remote: true, ...extraState, projection: proj } } } } };
};

test("V63-03: real T3 0.1.17 Fiber parses Effect DateTime.Utc, opaque worktreePath IDs, runs/streaming/runtimeRequests", async t => {
  const mkProj = (over = {}) => ({
    thread: { id: "t-r3", projectId: "proj-r3", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "你好远端", createdAt: { epochMilliseconds: 1797775204675 } }],
    runs: [{ status: "completed" }],
    runtimeRequests: [],
    full: true,
    ...over,
  });
  const h = createHarness();
  v63BindRoute(h, "t-r3");
  v63MountFiber(h, mkProj());
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());
  await flushRpc();
  const reports = rpcCalls(h, "thread:reportRemoteProjection");
  eq(reports.length, 1, "real T3 0.1.17 Fiber must produce a reportRemoteProjection");
  deep([reports[0].environmentId, reports[0].projectId, reports[0].worktreeId, reports[0].threadId], [v63RemoteEnv, "proj-r3", "main", "t-r3"]);
  eq("projectRoot" in reports[0] || "fallbackCwd" in reports[0], false);
  eq(reports[0].projection.running, false);
  eq(reports[0].projection.waitingUser, false);
  eq(reports[0].projection.interrupted, false);
  eq(reports[0].projection.messages[0].createdAt, 1797775204675);

  const build = h.hooks.buildRemoteProjectionPayload;
  eq(build(mkProj({ runs: [{ status: "running" }] }), "t-r3").running, true);
  eq(build(mkProj({ runs: [{ status: "running" }, { status: "completed" }] }), "t-r3").running, false);
  eq(build(mkProj({ runs: [{ status: "completed" }, { status: "rolled_back" }] }), "t-r3").running, false);
  eq(build(mkProj({ runs: [{ status: "interrupted" }] }), "t-r3").interrupted, true);
  eq(build(mkProj({ messages: [{ id: "m2", role: "assistant", text: "输出中", createdAt: { epochMilliseconds: 1797775204676 }, streaming: true }] }), "t-r3").running, true);
  eq(build(mkProj({ runtimeRequests: [{ id: "rq1", status: "pending", resolvedAt: null }] }), "t-r3").waitingUser, true);
  eq(build(mkProj({ runtimeRequests: [{ id: "rq2", status: "approved", resolvedAt: null }] }), "t-r3").waitingUser, false);
  eq(build(mkProj({ runtimeRequests: [{ id: "rq3", status: "pending", resolvedAt: 1797775204680 }] }), "t-r3").waitingUser, false);
  eq(build(mkProj({ messages: [{ id: "md", role: "user", text: "d", createdAt: new Date(1797775204700) }] }), "t-r3").messages[0].createdAt, 1797775204700);
  eq(build(mkProj({ messages: [{ id: "me", role: "user", text: "e", createdAt: { epochMillis: 1797775204701 } }] }), "t-r3").messages[0].createdAt, 1797775204701);
  eq(build(mkProj({ messages: [{ id: "mi", role: "user", text: "i", createdAt: { toISOString: () => "2026-12-21T00:00:00.000Z" } }] }), "t-r3").messages[0].createdAt, "2026-12-21T00:00:00.000Z");
  eq(build(mkProj({ messages: [{ id: "mv", role: "user", text: "v", createdAt: { valueOf: () => 1797775204702 } }] }), "t-r3").messages[0].createdAt, 1797775204702);

  // Linked worktreePath must map to opaque wt:<8hex> with zero raw path leakage.
  const hWt = createHarness();
  v63BindRoute(hWt, "t-r3-wt");
  v63MountFiber(hWt, mkProj({ thread: { id: "t-r3-wt", projectId: "proj-r3", worktreePath: "/Users/remote/repo-wt" } }));
  hWt.instance = await mountPlugin(hWt);
  t.after(() => hWt.instance.dispose());
  await flushRpc();
  const wtReport = rpcCalls(hWt, "thread:reportRemoteProjection")[0];
  ok(wtReport, "linked worktreePath Fiber must report");
  assert.match(wtReport.worktreeId, /^wt:[0-9a-f]{8}$/);
  excludes(JSON.stringify(wtReport), "/Users/remote", "repo-wt");
});

test("V63-04: idle remote thread schedules [2000, 5000, 10000, 18000, 28000] followups, cancels remaining on warm, fills on Tab, zero tab:predict", async t => {
  let warm = false, lastSeq = 0;
  const timers = new Map();
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection")) {
      lastSeq = p.projection.sequence;
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: lastSeq, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null };
    }
    if (a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: lastSeq, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: warm ? { sequence: lastSeq, text: "远端预热建议" } : null };
    }
    return defaultRpc(a, p);
  } });
  h.ctx.later = (fn, ms) => { timers.set(fn, ms); return fn; };
  h.ctx.cancelTimer = id => timers.delete(id);
  v63BindRoute(h, "t-r4");
  v63MountFiber(h, {
    thread: { id: "t-r4", projectId: "proj-r4", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "远端空闲对话", createdAt: { epochMilliseconds: 1797775204675 } }],
    runs: [{ status: "completed" }],
    full: true,
  });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();
  const expectedDelays = [2000, 5000, 10000, 18000, 28000];
  const rDelays = () => [...timers.values()].filter(ms => expectedDelays.includes(ms)).sort((a, b) => a - b);
  deep(rDelays(), expectedDelays, "idle remote thread must schedule [2000, 5000, 10000, 18000, 28000]");
  warm = true;
  const first = [...timers.entries()].find(([, ms]) => ms === 2000);
  ok(first, "2000ms timer must exist");
  timers.delete(first[0]);
  first[0]();
  await flushRpc();
  deep(rDelays(), [], "remaining 4 remote followup timers must cancel once tabSuggestion arrives");
  includes(ghostAt(h)?.textContent ?? "", "远端预热建议");
  pressTab(m);
  eq(m.calls.dispatch.length, 1);
  includes(m.calls.dispatch[0].text, "远端预热建议");
  eq(rpcCalls(h, "tab:predict").length, 0);
});

test("V63-05: remote companiond restart returning sync:null clears report cache and retries once without looping", async t => {
  let reports = 0, restarted = false, alwaysNullSync = false;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection")) {
      reports++;
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: alwaysNullSync ? null : { sequence: 7, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: reports === 2 && !alwaysNullSync ? { sequence: 7, text: "重启自愈建议" } : null };
    }
    if (a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: restarted ? null : { sequence: 7, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null };
    }
    return defaultRpc(a, p);
  } });
  v63BindRoute(h, "t-r5");
  v63MountFiber(h, {
    thread: { id: "t-r5", projectId: "proj-r5", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "远端会话", createdAt: { epochMilliseconds: 1797775204675 } }],
    sequence: 7,
    runs: [{ status: "completed" }],
    full: true,
  });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();
  eq(reports, 1);
  // Simulate companiond restart dropping remote memory state.
  restarted = true;
  click(h, "refresh");
  await flushRpc();
  eq(reports, 2, "must clear cache and re-report once when thread:state returns sync:null");
  includes(ghostAt(h)?.textContent ?? "", "重启自愈建议");
  eq(rpcCalls(h, "tab:predict").length, 0);

  // Guard against infinite retry when reportRemoteProjection also returns sync:null.
  alwaysNullSync = true;
  reports = 0;
  let tsCalls = 0;
  const hLoop = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection")) {
      reports++;
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: null, tabSuggestion: null };
    }
    if (a.endsWith("thread:state")) {
      tsCalls++;
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: null, tabSuggestion: null };
    }
    return defaultRpc(a, p);
  } });
  v63BindRoute(hLoop, "t-r5b");
  v63MountFiber(hLoop, {
    thread: { id: "t-r5b", projectId: "proj-r5", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "无循环", createdAt: { epochMilliseconds: 1797775204675 } }],
    sequence: 7,
    runs: [{ status: "completed" }],
    full: true,
  });
  hLoop.instance = await mountPlugin(hLoop);
  t.after(() => hLoop.instance.dispose());
  await flushRpc();
  eq(reports, 1);
  click(hLoop, "refresh");
  await flushRpc();
  eq(tsCalls, 1);
  eq(reports, 2, "must stop after single retry without looping");
});

test("V63-06: missing Fiber messages falls back to __t3HudRemoteRpc and rejects forged cross-env responses", async t => {
  const rpcLog = [];
  const validProj = {
    thread: { id: "t-r6", projectId: "proj-r6", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "来自RPC的投影", createdAt: { epochMilliseconds: 1797775204675 } }],
    runs: [{ status: "completed" }],
    sequence: 9,
    full: true,
  };
  const forgedProj = { ...validProj, environmentId: "99999999-9999-4999-8999-999999999999" };
  let mode = "forged";
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 9, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: { sequence: 9, text: "RPC兜底建议" } };
    }
    return defaultRpc(a, p);
  } });
  h.window.__t3HudRemoteRpc = async (envId, tag, payload, timeoutMs) => {
    rpcLog.push({ envId, tag, payload, timeoutMs });
    if (mode === "forged") return { ok: true, value: forgedProj };
    if (mode === "forged-thread") return { ok: true, value: { ...validProj, thread: { ...validProj.thread, environmentId: "99999999-9999-4999-8999-999999999999" } } };
    if (mode === "wrong-thread") return { ok: true, value: { ...validProj, thread: { ...validProj.thread, id: "other-thread" } } };
    return { ok: true, value: validProj };
  };
  v63BindRoute(h, "t-r6");
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();
  eq(rpcCalls(h, "thread:reportRemoteProjection").length, 0, "forged cross-env RPC response must be rejected");
  eq(rpcLog.length, 1);
  deep([rpcLog[0].envId, rpcLog[0].tag, rpcLog[0].payload.threadId, rpcLog[0].timeoutMs], [v63RemoteEnv, "orchestration.getThreadProjection", "t-r6", 4500]);

  mode = "forged-thread";
  click(h, "refresh"); await flushRpc();
  eq(rpcCalls(h, "thread:reportRemoteProjection").length, 0, "forged thread.environmentId must be rejected");

  mode = "wrong-thread";
  click(h, "refresh"); await flushRpc();
  eq(rpcCalls(h, "thread:reportRemoteProjection").length, 0, "mismatched threadId must be rejected");

  mode = "valid";
  click(h, "refresh"); await flushRpc();
  const reports = rpcCalls(h, "thread:reportRemoteProjection");
  eq(reports.length, 1, "valid RPC projection must report");
  deep([reports[0].environmentId, reports[0].projectId, reports[0].worktreeId, reports[0].threadId], [v63RemoteEnv, "proj-r6", "main", "t-r6"]);
  includes(ghostAt(h)?.textContent ?? "", "RPC兜底建议");
  eq(rpcCalls(h, "tab:predict").length, 0);

  // Partial Fiber with identity (no messages) must also trigger RPC fallback.
  const hPart = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 9, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: { sequence: 9, text: "部分Fiber兜底" } };
    }
    return defaultRpc(a, p);
  } });
  let partCalls = 0;
  hPart.window.__t3HudRemoteRpc = async (envId, tag, payload, timeoutMs) => {
    partCalls++;
    deep([envId, tag, payload.threadId, timeoutMs], [v63RemoteEnv, "orchestration.getThreadProjection", "t-r6p", 4500]);
    return { ok: true, value: { ...validProj, thread: { id: "t-r6p", projectId: "proj-r6", worktreePath: null } } };
  };
  v63BindRoute(hPart, "t-r6p");
  v63MountFiber(hPart, { thread: { id: "t-r6p", projectId: "proj-r6", worktreePath: null }, full: true });
  hPart.instance = await mountPlugin(hPart);
  t.after(() => hPart.instance.dispose());
  await flushRpc();
  eq(partCalls, 1);
  eq(rpcCalls(hPart, "thread:reportRemoteProjection").length, 1);
  eq(rpcCalls(hPart, "tab:predict").length, 0);
});

const v63MirrorSha256 = (s) => require("node:crypto").createHash("sha256").update(s).digest("hex");
const v63MirrorKeyRef = (tid) => {
  if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(tid)) return tid.toLowerCase();
  const h = v63MirrorSha256("t3-hub-companion-mirror-v1\0" + tid).slice(0, 32).split("");
  h[12] = "5";
  h[16] = ((parseInt(h[16], 16) & 3) | 8).toString(16);
  const c = h.join("");
  return `${c.slice(0, 8)}-${c.slice(8, 12)}-${c.slice(12, 16)}-${c.slice(16, 20)}-${c.slice(20)}`;
};
const v63MirrorRes = (obj) => ({ ok: true, value: { contents: JSON.stringify(obj) } });

test("V63-07: completed runs ignore stale todo_list/display-only running items while keeping active run, streaming, and legacy fallback", async () => {
  const { hooks } = await mounted();
  const build = hooks.buildRemoteProjectionPayload;
  const base = {
    thread: { id: "t-r7", projectId: "proj-r7", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "问", createdAt: { epochMilliseconds: 1797775204675 } }],
    full: true,
  };
  const staleTodo = build({
    ...base,
    runs: [{ status: "completed" }],
    turnItems: [
      { id: "td1", kind: "todo_list", status: "running" },
      { id: "td2", kind: "todo_list", status: "running" },
      { id: "td3", type: "todo_list", status: "running" },
    ],
  }, "t-r7");
  eq(staleTodo.running, false, "completed run must not be locked running by stale todo_list turnItems");
  eq(staleTodo.waitingUser, false);
  eq(staleTodo.interrupted, false);

  const staleExecOnCompleted = build({
    ...base,
    runs: [{ status: "completed" }],
    turnItems: [
      { id: "w1", kind: "tool_call", status: "waiting_user" },
      { id: "i1", kind: "tool_call", status: "interrupted" },
    ],
  }, "t-r7");
  eq(staleExecOnCompleted.waitingUser, false, "completed run must ignore stale waiting turnItem");
  eq(staleExecOnCompleted.interrupted, false, "completed run must ignore stale interrupted turnItem");

  eq(build({ ...base, runs: [{ status: "running" }], turnItems: [{ id: "td1", kind: "todo_list", status: "completed" }] }, "t-r7").running, true);
  eq(build({ ...base, runs: [{ status: "running" }], turnItems: [{ id: "w2", kind: "tool_call", status: "waiting_user" }] }, "t-r7").waitingUser, true);
  eq(build({
    ...base,
    runs: [{ status: "completed" }],
    messages: [{ id: "m2", role: "assistant", text: "流式", createdAt: { epochMilliseconds: 1797775204680 }, streaming: true }],
  }, "t-r7").running, true);

  // Legacy fixture without runs: display-only items ignored, execution items still honored.
  eq(build({
    ...base,
    turnItems: [
      { id: "d1", kind: "todo_list", status: "running" },
      { id: "d2", kind: "plan", status: "running" },
      { id: "d3", kind: "checkpoint", status: "running" },
      { id: "d4", type: "notification", status: "running" },
    ],
  }, "t-r7").running, false, "display-only items without runs must not report running");
  eq(build({ ...base, turnItems: [{ id: "tc1", kind: "tool_call", status: "running" }] }, "t-r7").running, true, "legacy fixture tool_call running must stay running");
});

test("V63-08: cross-device mirror hydrates Tab ghost, chatTurns, wiki, claims, and strategyCard with remote readonly", async t => {
  const tid = "thread:project:bdd43d:e9e45c";
  const pid = "proj-r8";
  const key = v63MirrorKeyRef(tid);
  const anchorHash = v63MirrorSha256("msg-a1");
  const mirrorWiki = v6Wiki({
    projectKey: pid,
    projectScan: { ...v6Wiki().projectScan, statusSummary: "Mac Studio 镜像总览状态8" },
  });
  const projectJson = {
    schemaVersion: 1,
    projectId: pid,
    wiki: mirrorWiki,
    strategyCard: {
      revision: 1,
      mode: "stable",
      items: [{ id: "st-8", kind: "goal", text: "Mac Studio 战略目标8", source: "manual" }],
      preferences: {},
      ephemeral: false,
    },
    claims: [{ ...CLAIM_EVIL, id: "mc-8", kind: "prohibition", polarity: "forbid", actor: "human", status: "confirmed", text: "Mac Studio 镜像红线约定8" }],
  };
  const threadJson = {
    schemaVersion: 1,
    projectId: pid,
    threadId: tid,
    blocked: false,
    anchorMessageIdHash: anchorHash,
    tabSuggestion: { text: "Mac Studio 镜像 Tab 建议8" },
    chatTurns: [
      { id: 101, threadId: tid, role: "user", text: "Mac Studio 历史提问8", createdAtMs: 1700000001000 },
      { id: 102, threadId: tid, role: "assistant", text: "Mac Studio 历史回答8", createdAtMs: 1700000002000 },
    ],
  };
  const readPaths = [];
  let wikiRpcCount = 0;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 7, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null };
    }
    if (a.endsWith("chat:history")) return { ok: true, turns: [] };
    if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
    if (a.endsWith("strategy:get")) return { ok: true, revision: 2, mode: "stable", items: [], preferences: {}, ephemeral: false };
    if (a === "companion:wiki:get") { wikiRpcCount++; return { ok: false, code: "REMOTE_UNAVAILABLE" }; }
    return defaultRpc(a, p);
  } });
  h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
    environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
  h.window.__t3HudRemoteRpc = async (envId, tag, payload, timeoutMs) => {
    eq(envId, v63RemoteEnv);
    eq(tag, "projects.readFile");
    eq(payload.cwd, "/Users/host/repo");
    eq(payload.allowMissing, true);
    eq(timeoutMs, 4500);
    readPaths.push(payload.relativePath);
    if (payload.relativePath === ".t3-hub/companion/project.json") return v63MirrorRes(projectJson);
    if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) return v63MirrorRes(threadJson);
    return { ok: true, value: { contents: "" } };
  };
  v63BindRoute(h, tid);
  v63MountFiber(h, {
    thread: { id: tid, projectId: pid, worktreePath: null },
    messages: [
      { id: "msg-u1", role: "user", text: "开始", createdAt: { epochMilliseconds: 1797775204675 } },
      { id: "msg-a1", role: "assistant", text: "已完成", createdAt: { epochMilliseconds: 1797775204690 } },
    ],
    runs: [{ status: "completed" }],
    full: true,
  });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();
  ok(readPaths.includes(".t3-hub/companion/project.json"));
  ok(readPaths.includes(`.t3-hub/companion/threads/${key}.json`));
  includes(ghostAt(h)?.textContent ?? "", "Mac Studio 镜像 Tab 建议8");
  eq(rpcCalls(h, "tab:predict").length, 0);
  pressTab(m);
  eq(m.calls.dispatch.length, 1);
  includes(m.calls.dispatch[0].text, "Mac Studio 镜像 Tab 建议8");

  openBubble(h); await flushRpc();
  includes(bubble(h).innerHTML, "Mac Studio 历史提问8", "Mac Studio 历史回答8");
  includes(pane(h).innerHTML, "Mac Studio 镜像红线约定8");

  navPage(h, "memory"); await flushRpc();
  const memToggle = bubble(h).querySelector('[data-bubble-action="studio-raw-memory-toggle"]');
  if (memToggle) { bubble(h).dispatch("click", { target: memToggle }); await flushRpc(); }
  includes(bubble(h).innerHTML, "Mac Studio 战略目标8");

  navPage(h, "arch"); await flushRpc();
  includes(bubble(h).innerHTML, "t3-wv-svg", "消息接单台");
  eq(wikiRpcCount, 0, "remote wiki:get must use mirrored project.json without hitting remote wiki RPC");
  const compileBtn = bubble(h).querySelector('[data-bubble-action="wiki-compile-now"]');
  ok(compileBtn && compileBtn.disabled, "wiki-compile-now must stay disabled on remote");

  navPage(h, "memory"); await flushRpc();
  includes(bubble(h).innerHTML, "老数据库结构一律不许改");
  const addRuleBtn = bubble(h).querySelector('[data-bubble-action="wiki-boundary-add"]');
  ok(addRuleBtn && addRuleBtn.disabled, "wiki-boundary-add must stay disabled on remote");
  for (const bBtn of bubble(h).querySelectorAll('[data-bubble-action="wiki-boundary-set"]')) {
    eq(bBtn.disabled, true, "wiki-boundary-set must stay disabled on remote");
  }
});

test("V63-09: stale anchorMessageIdHash drops tabSuggestion; mismatched projectId/threadId or blocked:true reject mirror", async t => {
  const pid = "proj-r9";
  const cases = [
    {
      name: "stale-anchor",
      tid: "thread:r9:stale",
      proj: { schemaVersion: 1, projectId: pid },
      thr: {
        schemaVersion: 1, projectId: pid, threadId: "thread:r9:stale", blocked: false,
        anchorMessageIdHash: v63MirrorSha256("old-msg"),
        tabSuggestion: { text: "过期镜像建议9" },
        chatTurns: [{ id: 1, role: "assistant", text: "正常镜像侧聊9", createdAtMs: 100 }],
      },
      expectGhost: false,
      expectChat: true,
      expectClaim: false,
    },
    {
      name: "wrong-project-id",
      tid: "thread:r9:badproj",
      proj: { schemaVersion: 1, projectId: "other-proj", claims: [{ ...CLAIM_EVIL, id: "x1", text: "跨项目伪造约定9" }], wiki: v6Wiki({ projectKey: "other-proj" }) },
      thr: { schemaVersion: 1, projectId: "other-proj", threadId: "thread:r9:badproj", tabSuggestion: { text: "伪造Tab9" }, chatTurns: [{ id: 2, role: "assistant", text: "伪造侧聊9", createdAtMs: 100 }] },
      expectGhost: false,
      expectChat: false,
      expectClaim: false,
    },
    {
      name: "wrong-thread-id",
      tid: "thread:r9:badtid",
      proj: { schemaVersion: 1, projectId: pid },
      thr: { schemaVersion: 1, projectId: pid, threadId: "other-thread", tabSuggestion: { text: "跨线程Tab9" }, chatTurns: [{ id: 3, role: "assistant", text: "跨线程侧聊9", createdAtMs: 100 }] },
      expectGhost: false,
      expectChat: false,
      expectClaim: false,
    },
    {
      name: "blocked-thread",
      tid: "thread:r9:blocked",
      proj: { schemaVersion: 1, projectId: pid },
      thr: {
        schemaVersion: 1, projectId: pid, threadId: "thread:r9:blocked", blocked: true,
        anchorMessageIdHash: v63MirrorSha256("msg-a9"),
        tabSuggestion: { text: "被拦截Tab9" },
        claims: [{ ...CLAIM_EVIL, id: "xb", text: "被拦截约定9" }],
        riskAlert: { sequence: 9, fingerprint: "fp-b", boundarySummary: "被拦截告警9", question: "被拦截?", createdAtMs: 10, options: [{ id: "o1", label: "ok" }] },
        chatTurns: [{ id: 4, role: "assistant", text: "被拦截侧聊9", createdAtMs: 100 }],
      },
      expectGhost: false,
      expectChat: false,
      expectClaim: false,
    },
  ];
  for (const c of cases) {
    const key = v63MirrorKeyRef(c.tid);
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("thread:reportRemoteProjection")) {
        return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 7, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null };
      }
      if (a.endsWith("chat:history")) return { ok: true, turns: [] };
      if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
      return defaultRpc(a, p);
    } });
    h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
      environmentId === v63RemoteEnv && threadId === c.tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
    h.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
      if (payload.relativePath === ".t3-hub/companion/project.json") return v63MirrorRes(c.proj);
      if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) return v63MirrorRes(c.thr);
      return { ok: true, value: { contents: "" } };
    };
    v63BindRoute(h, c.tid);
    v63MountFiber(h, {
      thread: { id: c.tid, projectId: pid, worktreePath: null },
      messages: [{ id: "msg-a9", role: "assistant", text: "最新回复", createdAt: { epochMilliseconds: 1797775204690 } }],
      runs: [{ status: "completed" }],
      full: true,
    });
    const m = h.mountComposer();
    h.instance = await mountPlugin(h);
    t.after(() => { h.instance.dispose(); m.shell.remove(); });
    await flushRpc();
    eq(Boolean(ghostAt(h)?.textContent?.trim()), c.expectGhost, `${c.name}: ghost expectation`);
    openBubble(h); await flushRpc();
    if (c.expectChat) includes(bubble(h).innerHTML, "正常镜像侧聊9");
    else excludes(bubble(h).innerHTML, "伪造侧聊9", "跨线程侧聊9", "被拦截侧聊9", "被拦截告警9");
    if (!c.expectClaim) excludes(pane(h).innerHTML, "跨项目伪造约定9", "被拦截约定9");
    eq(rpcCalls(h, "tab:predict").length, 0);
  }
});

test("V63-10: companionMirrorKey returns deterministic UUIDv5 matching Rust SHA-256 formula and lowercases UUIDs", async t => {
  const nonUuid = "thread:project:bdd43d:e9e45c";
  const expectedNonUuid = "2aab7518-a7f2-5a7f-969e-0400ea25b5a2";
  eq(v63MirrorKeyRef(nonUuid), expectedNonUuid);
  const rawUuid = "AABBCCDD-1122-3344-5566-778899AABBCC";
  const expectedUuid = rawUuid.toLowerCase();
  for (const [tid, expectedPath] of [
    [nonUuid, `.t3-hub/companion/threads/${expectedNonUuid}.json`],
    [rawUuid, `.t3-hub/companion/threads/${expectedUuid}.json`],
  ]) {
    const paths = [];
    const h = createHarness();
    h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
      environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
    h.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
      paths.push(payload.relativePath);
      return { ok: true, value: { contents: "" } };
    };
    v63BindRoute(h, tid);
    v63MountFiber(h, {
      thread: { id: tid, projectId: "proj-r10", worktreePath: null },
      messages: [{ id: "m1", role: "user", text: "u", createdAt: { epochMilliseconds: 1797775204675 } }],
      runs: [{ status: "completed" }],
      full: true,
    });
    h.instance = await mountPlugin(h);
    t.after(() => h.instance.dispose());
    await flushRpc();
    ok(paths.includes(expectedPath), `expected mirror path ${expectedPath}, got ${JSON.stringify(paths)}`);
  }
});

test("V63-11: remote mirror tabSuggestion is fail-closed without anchor and blocked by newer user/streaming messages", async t => {
  const pid = "proj-r11";
  const cases = [
    {
      name: "null-anchor",
      tid: "thread:r11:null-anchor",
      anchor: null,
      fiber: {
        thread: { id: "thread:r11:null-anchor", projectId: pid, worktreePath: null },
        messages: [{ id: "msg-a1", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }],
        runs: [{ status: "completed" }],
        full: true,
      },
      expectGhost: false,
    },
    {
      name: "empty-anchor",
      tid: "thread:r11:empty-anchor",
      anchor: "",
      fiber: {
        thread: { id: "thread:r11:empty-anchor", projectId: pid, worktreePath: null },
        messages: [{ id: "msg-a1", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }],
        runs: [{ status: "completed" }],
        full: true,
      },
      expectGhost: false,
    },
    {
      name: "missing-anchor",
      tid: "thread:r11:missing-anchor",
      anchor: undefined,
      fiber: {
        thread: { id: "thread:r11:missing-anchor", projectId: pid, worktreePath: null },
        messages: [{ id: "msg-a1", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }],
        runs: [{ status: "completed" }],
        full: true,
      },
      expectGhost: false,
    },
    {
      name: "newer-user-after-assistant",
      tid: "thread:r11:newer-user",
      anchor: v63MirrorSha256("msg-a1"),
      fiber: {
        thread: { id: "thread:r11:newer-user", projectId: pid, worktreePath: null },
        messages: [
          { id: "msg-a1", role: "assistant", text: "旧回复", createdAt: { epochMilliseconds: 1797775204690 } },
          { id: "msg-u2", role: "user", text: "老板追问新问题", createdAt: { epochMilliseconds: 1797775204700 } },
        ],
        runs: [{ status: "completed" }],
        full: true,
      },
      expectGhost: false,
    },
    {
      name: "newer-user-in-turnItems",
      tid: "thread:r11:turnitem-user",
      anchor: v63MirrorSha256("msg-a1"),
      fiber: {
        thread: { id: "thread:r11:turnitem-user", projectId: pid, worktreePath: null },
        messages: [{ id: "msg-a1", role: "assistant", text: "旧回复", createdAt: { epochMilliseconds: 1797775204690 } }],
        turnItems: [{ id: "msg-u2", kind: "user_message", text: "追问", createdAt: { epochMilliseconds: 1797775204700 } }],
        runs: [{ status: "completed" }],
        full: true,
      },
      expectGhost: false,
    },
    {
      name: "matched-assistant-in-turnItems",
      tid: "thread:r11:turnitem-asst",
      anchor: v63MirrorSha256("msg-a2"),
      fiber: {
        thread: { id: "thread:r11:turnitem-asst", projectId: pid, worktreePath: null },
        messages: [{ id: "msg-u1", role: "user", text: "开始", createdAt: { epochMilliseconds: 1797775204680 } }],
        turnItems: [{ id: "msg-a2", kind: "assistant_message", text: "已完成", createdAt: { epochMilliseconds: 1797775204690 } }],
        runs: [{ status: "completed" }],
        full: true,
      },
      expectGhost: true,
    },
  ];
  for (const c of cases) {
    const key = v63MirrorKeyRef(c.tid);
    const thr = {
      schemaVersion: 1, projectId: pid, threadId: c.tid, blocked: false,
      ...(c.anchor !== undefined ? { anchorMessageIdHash: c.anchor } : {}),
      tabSuggestion: { text: "镜像建议11" },
    };
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("thread:reportRemoteProjection")) {
        return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 7, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null };
      }
      if (a.endsWith("chat:history")) return { ok: true, turns: [] };
      if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
      return defaultRpc(a, p);
    } });
    h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
      environmentId === v63RemoteEnv && threadId === c.tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
    h.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
      if (payload.relativePath === ".t3-hub/companion/project.json") return v63MirrorRes({ schemaVersion: 1, projectId: pid });
      if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) return v63MirrorRes(thr);
      return { ok: true, value: { contents: "" } };
    };
    v63BindRoute(h, c.tid);
    v63MountFiber(h, c.fiber);
    const m = h.mountComposer();
    h.instance = await mountPlugin(h);
    t.after(() => { h.instance.dispose(); m.shell.remove(); });
    await flushRpc();
    eq(Boolean(ghostAt(h)?.textContent?.trim()), c.expectGhost, `${c.name}: ghost expectation`);
  }
});

test("V63-12: remote mirrored riskAlert can be dismissed locally without RPC, unlocks Tab ghost, and shows newer alerts", async t => {
  const tid = "thread:r12:risk";
  const pid = "proj-r12";
  const key = v63MirrorKeyRef(tid);
  const anchorHash = v63MirrorSha256("msg-a12");
  let currentAlert = {
    sequence: 7,
    fingerprint: "fp-remote-1",
    boundarySummary: "远端红线边界12",
    question: "远端是否允许修改接口？",
    options: [
      { id: "o1", label: "先保留现状", recommended: true },
      { id: "o2", label: "按新契约改" },
    ],
    createdAtMs: 1700000001000,
  };
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection") || a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 7, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null, riskAlert: null };
    }
    if (a.endsWith("chat:history")) return { ok: true, turns: [] };
    if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
    return defaultRpc(a, p);
  } });
  h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
    environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
  h.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
    if (payload.relativePath === ".t3-hub/companion/project.json") return v63MirrorRes({ schemaVersion: 1, projectId: pid });
    if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) {
      return v63MirrorRes({
        schemaVersion: 1, projectId: pid, threadId: tid, blocked: false,
        anchorMessageIdHash: anchorHash,
        tabSuggestion: { text: "远端解锁后的Tab建议12" },
        riskAlert: currentAlert,
      });
    }
    return { ok: true, value: { contents: "" } };
  };
  v63BindRoute(h, tid);
  v63MountFiber(h, {
    thread: { id: tid, projectId: pid, worktreePath: null },
    messages: [{ id: "msg-a12", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }],
    runs: [{ status: "completed" }],
    full: true,
  });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();

  // Initial load: riskAlert opens discussion and blocks Tab ghost.
  includes(bubble(h).innerHTML, "远端红线边界12", "远端是否允许修改接口？");
  eq(ghostAt(h)?.textContent?.trim() ?? "", "", "active riskAlert must block Tab ghost");

  // Dismiss locally via discussion-later: zero remote wiki:dismissAlert RPC.
  bubbleAction(h, "discussion-later");
  await flushRpc();
  eq(rpcCalls(h, "wiki:dismissAlert").length, 0, "remote dismissal must never call wiki:dismissAlert");

  // Reload reading the SAME mirror riskAlert: alert stays suppressed, Tab ghost unlocks!
  click(h, "refresh");
  await sleep(25);
  excludes(bubble(h).innerHTML, "远端是否允许修改接口？");
  includes(ghostAt(h)?.textContent ?? "", "远端解锁后的Tab建议12");
  pressTab(m);
  eq(m.calls.dispatch.length, 1);
  includes(m.calls.dispatch[0].text, "远端解锁后的Tab建议12");
  eq(rpcCalls(h, "wiki:dismissAlert").length, 0);

  // Host produces a NEW (sequence, fingerprint) riskAlert -> pops up again and clears Tab ghost!
  currentAlert = {
    sequence: 8,
    fingerprint: "fp-remote-2",
    boundarySummary: "远端新告警边界12B",
    question: "新的远端风险确认？",
    options: [{ id: "n1", label: "暂停检查", recommended: true }],
    createdAtMs: 1700000002000,
  };
  click(h, "refresh");
  await sleep(25);
  includes(bubble(h).innerHTML, "远端新告警边界12B", "新的远端风险确认？");
  eq(ghostAt(h)?.textContent?.trim() ?? "", "", "new riskAlert must clear Tab ghost");

  // Dismiss via discussion-submit: still zero wiki:dismissAlert RPC and stays suppressed on reload.
  bubbleAction(h, "discussion-submit");
  await flushRpc();
  eq(rpcCalls(h, "wiki:dismissAlert").length, 0);
  click(h, "refresh");
  await sleep(25);
  excludes(bubble(h).innerHTML, "新的远端风险确认？");
});

test("V63-13: remote projection recognizes preparing/waiting/waiting_user runs and picks latest run by timestamp", async () => {
  const { hooks } = await mounted();
  const build = hooks.buildRemoteProjectionPayload;
  const base = {
    thread: { id: "t-r13", projectId: "proj-r13", worktreePath: null },
    messages: [{ id: "m1", role: "user", text: "问", createdAt: { epochMilliseconds: 1797775204675 } }],
    full: true,
  };
  const preparing = build({ ...base, runs: [{ status: "preparing" }] }, "t-r13");
  eq(preparing.running, true, "preparing run must report running:true");
  eq(preparing.waitingUser, false);

  const waiting = build({ ...base, runs: [{ status: "waiting" }] }, "t-r13");
  eq(waiting.waitingUser, true, "waiting run must report waitingUser:true without runtimeRequests");
  eq(waiting.running, false);

  const waitingUser = build({ ...base, runs: [{ status: "waiting_user" }] }, "t-r13");
  eq(waitingUser.waitingUser, true, "waiting_user run must report waitingUser:true");
  eq(waitingUser.running, false);

  // Reverse-ordered runs: latest timestamp is running -> running:true.
  const revRunning = build({
    ...base,
    runs: [
      { status: "running", updatedAt: 2000 },
      { status: "completed", updatedAt: 1000 },
    ],
  }, "t-r13");
  eq(revRunning.running, true, "latest timestamp run (running) must win over older trailing completed run");

  // Reverse-ordered runs: latest timestamp is completed + stale todo_list running -> idle.
  const revCompleted = build({
    ...base,
    runs: [
      { status: "completed", updatedAt: 2000 },
      { status: "running", updatedAt: 1000 },
    ],
    turnItems: [{ id: "td1", kind: "todo_list", status: "running" }],
  }, "t-r13");
  eq(revCompleted.running, false, "latest timestamp run (completed) must stay idle despite stale todo_list");
  eq(revCompleted.waitingUser, false);

  // Same timestamp tie-broken by ordinal.
  const ordWin = build({
    ...base,
    runs: [
      { status: "preparing", requestedAt: { epochMilliseconds: 3000 }, ordinal: 2 },
      { status: "completed", requestedAt: { epochMilliseconds: 3000 }, ordinal: 1 },
    ],
  }, "t-r13");
  eq(ordWin.running, true, "higher ordinal on same timestamp must win");
});

test("V63-14: remote same-sequence refresh preserves active riskAlert card without deadlock and clears when host clears", async t => {
  const tid = "thread:r14:risk-refresh";
  const pid = "proj-r14";
  const key = v63MirrorKeyRef(tid);
  const anchorHash = v63MirrorSha256("msg-a14");
  let mirrorAlert = {
    sequence: 9,
    fingerprint: "fp-r14-active",
    boundarySummary: "远端常驻边界14",
    question: "刷新后拍板卡还活着吗？",
    options: [
      { id: "o1", label: "继续保底", recommended: true },
      { id: "o2", label: "改走备选" },
    ],
    createdAtMs: 1700000014000,
  };
  let mirrorDelayMs = 15;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection") || a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 9, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null, riskAlert: null };
    }
    if (a.endsWith("chat:history")) return { ok: true, turns: [] };
    if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
    return defaultRpc(a, p);
  } });
  h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
    environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
  h.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
    if (mirrorDelayMs > 0) await sleep(mirrorDelayMs);
    if (payload.relativePath === ".t3-hub/companion/project.json") return v63MirrorRes({ schemaVersion: 1, projectId: pid });
    if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) {
      return v63MirrorRes({
        schemaVersion: 1, projectId: pid, threadId: tid, blocked: false,
        anchorMessageIdHash: anchorHash,
        tabSuggestion: { text: "宿主清空告警后的建议14" },
        riskAlert: mirrorAlert,
      });
    }
    return { ok: true, value: { contents: "" } };
  };
  v63BindRoute(h, tid);
  v63MountFiber(h, {
    thread: { id: tid, projectId: pid, worktreePath: null },
    messages: [{ id: "msg-a14", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }],
    runs: [{ status: "completed" }],
    full: true,
  });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await sleep(40);

  // Initial load opens discussion card for mirrored riskAlert and blocks Tab ghost.
  includes(bubble(h).innerHTML, "远端常驻边界14", "刷新后拍板卡还活着吗？");
  eq(ghostAt(h)?.textContent?.trim() ?? "", "", "active riskAlert blocks Tab ghost");

  // Same-sequence refresh (thread:state resolves BEFORE delayed mirrorPromise!):
  // Discussion card must survive intact (not wiped by thread:state riskAlert:null + autoPopupSeen deadlock).
  click(h, "refresh");
  await sleep(45);
  includes(bubble(h).innerHTML, "远端常驻边界14", "刷新后拍板卡还活着吗？");
  eq(ghostAt(h)?.textContent?.trim() ?? "", "", "riskAlert must still block Tab ghost after same-seq refresh");

  // Now host clears riskAlert on disk (same sequence!) -> refresh must clear riskAlert & unlock Tab ghost!
  mirrorAlert = null;
  mirrorDelayMs = 5;
  click(h, "refresh");
  await sleep(35);
  excludes(bubble(h).innerHTML, "刷新后拍板卡还活着吗？");
  includes(ghostAt(h)?.textContent ?? "", "宿主清空告警后的建议14");
});

test("V63-15: remote mirrored strategyCard overwrites authoritatively after host forget/apply or mirror removal", async t => {
  const tid = "thread:r15:strategy-forget";
  const pid = "proj-r15";
  const key = v63MirrorKeyRef(tid);
  let projectMirror = {
    schemaVersion: 1,
    projectId: pid,
    strategyCard: {
      revision: 3,
      mode: "stable",
      items: [
        { id: "s-keep", kind: "goal", text: "常规保留目标15", source: "manual" },
        { id: "s-secret", kind: "redline", text: "待遗忘敏感红线15", source: "manual" },
      ],
      preferences: {},
    },
  };
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection") || a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 5, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null, riskAlert: null };
    }
    if (a.endsWith("strategy:get")) return { ok: true, revision: 0, mode: "stable", items: [], preferences: {} };
    if (a.endsWith("chat:history")) return { ok: true, turns: [] };
    if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
    return defaultRpc(a, p);
  } });
  h.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
    environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
  h.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
    if (payload.relativePath === ".t3-hub/companion/project.json") {
      return projectMirror ? v63MirrorRes(projectMirror) : { ok: true, value: { contents: "" } };
    }
    if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) {
      return v63MirrorRes({ schemaVersion: 1, projectId: pid, threadId: tid, blocked: false });
    }
    return { ok: true, value: { contents: "" } };
  };
  v63BindRoute(h, tid);
  v63MountFiber(h, {
    thread: { id: tid, projectId: pid, worktreePath: null },
    messages: [{ id: "msg-a15", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }],
    runs: [{ status: "completed" }],
    full: true,
  });
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();

  // Open memory tab to inspect rendered strategyCard items.
  openBubble(h);
  await flushRpc();
  bubbleAction(h, "view-steward");
  await flushRpc();
  includes(bubble(h).innerHTML, "常规保留目标15", "待遗忘敏感红线15");

  // (a) Host executes ledger:forget -> same revision (3), secret item scrubbed, mode toggled to active!
  projectMirror = {
    schemaVersion: 1,
    projectId: pid,
    strategyCard: {
      revision: 3,
      mode: "active",
      items: [{ id: "s-keep", kind: "goal", text: "常规保留目标15", source: "manual" }],
      preferences: {},
    },
  };
  click(h, "refresh");
  await sleep(30);
  includes(bubble(h).innerHTML, "常规保留目标15");
  excludes(bubble(h).innerHTML, "待遗忘敏感红线15");

  // (b) Host scrubs ALL items -> items: [] at same revision (3).
  projectMirror = {
    schemaVersion: 1,
    projectId: pid,
    strategyCard: { revision: 3, mode: "stable", items: [], preferences: {} },
  };
  click(h, "refresh");
  await sleep(30);
  excludes(bubble(h).innerHTML, "常规保留目标15", "待遗忘敏感红线15");

  // (c) Host adds a new item, then mirror project.json disappears completely -> must clear stale card!
  projectMirror = {
    schemaVersion: 1,
    projectId: pid,
    strategyCard: {
      revision: 4,
      mode: "stable",
      items: [{ id: "s-new", kind: "goal", text: "临时镜像目标15C", source: "manual" }],
      preferences: {},
    },
  };
  click(h, "refresh");
  await sleep(30);
  includes(bubble(h).innerHTML, "临时镜像目标15C");

  projectMirror = null;
  click(h, "refresh");
  await sleep(30);
  excludes(bubble(h).innerHTML, "临时镜像目标15C");
});

test("V69-01: buildRemoteProjectionPayload clips oversized remote payloads to <= 512 KiB, keeps latest & head/tail, preserves streaming/floor/sequence stability", async () => {
  const { hooks } = await mounted();
  const build = hooks.buildRemoteProjectionPayload;
  const MAX_WIRE = 512 * 1024;
  const utf8Len = (v) => Buffer.byteLength(JSON.stringify(v), "utf8");
  const baseTs = 1797775200000;

  // 1) Fast path: normal small projection passes through verbatim and strips forged clipped:true.
  const smallRaw = {
    thread: { id: "t-v69-small", projectId: "proj-v69", worktreePath: null },
    messages: [
      { id: "s1", role: "user", text: "你好", createdAt: baseTs + 1, clipped: true },
      { id: "s2", role: "assistant", text: "收到，保持原样。", createdAt: baseTs + 2 },
    ],
    runs: [{ status: "completed" }],
    full: true,
  };
  const smallPayload = build(smallRaw, "t-v69-small", "scope-v69-small");
  eq(smallPayload.full, true, "fast path must keep full:true");
  for (const field of ["windowed", "omittedStreaming", "omittedMessageIds", "omittedMessageIdsComplete"]) {
    eq(Object.prototype.hasOwnProperty.call(smallPayload, field), false, `fast path must omit ${field}`);
  }
  eq(smallPayload.messages.every((m) => !Object.prototype.hasOwnProperty.call(m, "clipped")), true, "fast path must strip forged clipped flag");
  eq(JSON.stringify(smallPayload.messages.map((m) => [m.messageId, m.text])), JSON.stringify([["s1", "你好"], ["s2", "收到，保持原样。"]]));

  // 2) Oversized path: 60 long CJK messages + 1 giant 180 KB message (> 900 KB total).
  const msgs = [];
  for (let i = 0; i < 60; i++) {
    msgs.push({
      id: `m-${i}`,
      role: i % 2 === 0 ? "user" : "assistant",
      text: `第${i}条远端中文长消息-${"稳".repeat(4200)}`,
      createdAt: baseTs + i * 10,
      ...(i === 0 ? { streaming: true } : {}),
    });
  }
  const headMark = "HEAD_GOAL_MARKER_V69";
  const tailMark = "TAIL_CONCLUSION_MARKER_V69";
  const giantBody = "A".repeat(16383) + "😀" + "B".repeat(140000) + "😀" + "C".repeat(49151);
  msgs.push({
    id: "m-giant",
    role: "assistant",
    text: headMark + giantBody.slice(headMark.length, giantBody.length - tailMark.length) + tailMark,
    createdAt: baseTs + 700,
  });
  const bigRaw = {
    thread: { id: "t-v69-big", projectId: "proj-v69", worktreePath: null },
    messages: msgs,
    runs: [{ status: "completed" }],
    full: true,
  };
  ok(utf8Len(msgs) > 900 * 1024, `fixture must exceed 900 KB, got ${utf8Len(msgs)}`);
  const p1 = build(bigRaw, "t-v69-big", "scope-v69-big");
  const p2 = build(bigRaw, "t-v69-big", "scope-v69-big");
  ok(p1, "oversized payload must still build");
  ok(utf8Len(p1.messages) <= MAX_WIRE, `messages bytes ${utf8Len(p1.messages)} must be <= ${MAX_WIRE}`);
  ok(utf8Len(p1) <= MAX_WIRE, `full payload bytes ${utf8Len(p1)} must be <= ${MAX_WIRE}`);
  ok(p1.messages.length < msgs.length && p1.messages.length >= 2, "must drop old messages while keeping recent window");
  eq(p1.messages.at(-1).messageId, "m-giant", "latest message must be preserved");
  eq(p1.full, false, "sliding-window drop must emit full:false");
  eq(p1.windowed, true, "sliding-window drop must emit windowed:true");
  eq(p1.omittedStreaming, true, "streaming message outside window must set omittedStreaming:true");
  eq(p1.omittedMessageIdsComplete, true, "sliding-window drop within 256 KiB ID cap must set omittedMessageIdsComplete:true");
  const expectedOmitted = msgs.slice(0, msgs.length - p1.messages.length).map((m) => m.id);
  ok(Array.isArray(p1.omittedMessageIds), "omittedMessageIds must be an array");
  deep(Array.from(p1.omittedMessageIds), expectedOmitted, "omittedMessageIds must equal all omitted non-deleted message IDs");
  eq(p1.messages.at(-1).clipped, true, "truncated giant message must set clipped:true");
  eq(p1.messages.slice(0, -1).every((m) => !Object.prototype.hasOwnProperty.call(m, "clipped")), true, "unclipped retained messages must not set clipped");
  eq(p1.messages[0].messageId, `m-${msgs.length - p1.messages.length}`, "kept window must stay in original chronological order");
  ok(p1.messages.at(-1).text.startsWith(headMark), "clipped message must keep head goal");
  ok(p1.messages.at(-1).text.endsWith(tailMark), "clipped message must keep tail conclusion");
  includes(p1.messages.at(-1).text, "\n…\n");
  ok(p1.messages.at(-1).text.length <= 65539, `clipped message length ${p1.messages.at(-1).text.length} out of bounds`);
  eq(p1.running, true, "streaming flag on clipped-out older message must keep running:true");
  ok(p1.sequence >= baseTs + 700 + msgs.length, "floor must use unclipped maxCreated + totalCount");
  eq(p2.sequence, p1.sequence, "repeated calls must keep deterministic sequence");
  deep(p2, p1, "repeated calls must produce identical payload");

  // 2b) Omitted streaming message finishes -> omittedStreaming flips false, running flips false, sequence advances.
  const msgsDone = msgs.map((m, idx) => (idx === 0 ? { ...m, streaming: false } : m));
  const pDone = build({ ...bigRaw, messages: msgsDone }, "t-v69-big", "scope-v69-big");
  eq(pDone.full, false);
  eq(pDone.windowed, true);
  eq(pDone.omittedStreaming, false, "settled omitted message must clear omittedStreaming");
  eq(pDone.running, false, "settled omitted message must clear running");
  eq(pDone.omittedMessageIdsComplete, true);
  deep(Array.from(pDone.omittedMessageIds), expectedOmitted);
  ok(pDone.sequence > p1.sequence, `sequence must advance when omittedStreaming flips (${pDone.sequence} > ${p1.sequence})`);

  // 2c) Omitted message deleted (even with streaming:true) or rolled back -> excluded from omittedMessageIds and sequence advances.
  const msgsMutated = msgsDone
    .filter((m) => m.id !== "m-2")
    .map((m) => (m.id === "m-1" ? { ...m, deleted: true, streaming: true } : m));
  const pMut = build({ ...bigRaw, messages: msgsMutated }, "t-v69-big", "scope-v69-big");
  eq(pMut.full, false);
  eq(pMut.windowed, true);
  eq(pMut.omittedStreaming, false, "deleted omitted message must not set omittedStreaming");
  eq(pMut.omittedMessageIdsComplete, true);
  const keptMutSet = new Set(pMut.messages.map((m) => m.messageId));
  const expectedMutOmitted = msgsMutated.filter((m) => !m.deleted && !keptMutSet.has(m.id)).map((m) => m.id);
  deep(Array.from(pMut.omittedMessageIds), expectedMutOmitted, "omittedMessageIds must exclude deleted, rolled-back, and kept messages");
  eq(pMut.omittedMessageIds.includes("m-1"), false, "deleted omitted message must not appear in omittedMessageIds");
  eq(pMut.omittedMessageIds.includes("m-2"), false, "rolled-back omitted message must not appear in omittedMessageIds");
  ok(pMut.sequence > pDone.sequence, `sequence must advance when omittedMessageIds changes (${pMut.sequence} > ${pDone.sequence})`);

  // 3) Single 800 KB giant message: never clipped to empty array, total <= 512 KiB, no lone surrogates.
  const singleRaw = {
    thread: { id: "t-v69-one", projectId: "proj-v69", worktreePath: null },
    messages: [{
      id: "m-one",
      role: "assistant",
      text: "START_" + "x".repeat(16377) + "🚀" + "y".repeat(760000) + "🚀" + "z".repeat(49147) + "_END",
      createdAt: baseTs + 900,
    }],
    runs: [{ status: "completed" }],
    full: true,
  };
  ok(utf8Len(singleRaw.messages) > 800 * 1024, "single message fixture must exceed 800 KB");
  const single = build(singleRaw, "t-v69-one", "scope-v69-one");
  eq(single.messages.length, 1, "single oversized message must never clip to []");
  eq(single.full, true, "single clipped message with zero dropped messages must keep full:true");
  for (const field of ["windowed", "omittedStreaming", "omittedMessageIds", "omittedMessageIdsComplete"]) {
    eq(Object.prototype.hasOwnProperty.call(single, field), false, `untruncated single-message clip must omit ${field}`);
  }
  eq(single.messages[0].clipped, true, "single clipped message must set clipped:true");
  ok(utf8Len(single.messages) <= MAX_WIRE && utf8Len(single) <= MAX_WIRE, "single clipped message must fit within 512 KiB");
  ok(single.messages[0].text.startsWith("START_") && single.messages[0].text.endsWith("_END"));
  includes(single.messages[0].text, "\n…\n");
  assert.doesNotMatch(single.messages[0].text, /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/, "clip must not split UTF-16 surrogate pairs");
});

test("V69-02: resolveRemoteProjectRoot falls back to providerSessions in reverse order, rejects invalid paths, and hydrates remote tabSuggestion", async t => {
  const tid = "thread:v69:provider-sessions";
  const pid = "proj-v69-ps";
  const key = v63MirrorKeyRef(tid);
  const anchorHash = v63MirrorSha256("msg-ps-a1");
  const readCwds = [];
  let sessions = [
    { cwd: "/Users/mac/older-repo" },
    { workspaceRoot: "/Users/mac/latest-ws" },
    { cwd: "/Users/mac/../escape", workspaceRoot: "relative/path" },
    { cwd: "/Users/mac/bad\nroot", workspaceRoot: "/Users/mac/ctrl\x7f" },
  ];
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection") || a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 12, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null, riskAlert: null };
    }
    return defaultRpc(a, p);
  } });
  // Intentionally omit __t3HudRemoteProject AND mount no Fiber so propsScope is empty.
  h.window.__t3HudRemoteRpc = async (_envId, tag, payload) => {
    if (tag === "orchestration.getThreadProjection") {
      return {
        ok: true,
        value: {
          thread: { id: tid, projectId: pid, worktreePath: null },
          messages: [{ id: "msg-ps-a1", role: "assistant", text: "远端完成", createdAt: { epochMilliseconds: 1797775204710 } }],
          providerSessions: sessions,
          runs: [{ status: "completed" }],
          full: true,
        },
      };
    }
    if (tag === "projects.readFile") {
      readCwds.push(payload.cwd);
      if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) {
        return v63MirrorRes({
          schemaVersion: 1,
          projectId: pid,
          threadId: tid,
          blocked: false,
          anchorMessageIdHash: anchorHash,
          tabSuggestion: { text: "providerSessions兜底建议69" },
        });
      }
      return { ok: true, value: { contents: "" } };
    }
    return { ok: false };
  };
  v63BindRoute(h, tid);
  const m = h.mountComposer();
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  await flushRpc();
  ok(readCwds.length >= 2 && readCwds.every((c) => c === "/Users/mac/latest-ws"), `expected reverse-scanned valid workspaceRoot, got ${JSON.stringify(readCwds)}`);
  includes(ghostAt(h)?.textContent ?? "", "providerSessions兜底建议69");
  eq(rpcCalls(h, "tab:predict").length, 0);

  // All invalid providerSessions entries -> rejected, zero projects.readFile calls.
  const hBad = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:reportRemoteProjection") || a.endsWith("thread:state")) {
      return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: 13, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null, riskAlert: null };
    }
    return defaultRpc(a, p);
  } });
  const badReadCwds = [];
  hBad.window.__t3HudRemoteRpc = async (_envId, tag, payload) => {
    if (tag === "orchestration.getThreadProjection") {
      return {
        ok: true,
        value: {
          thread: { id: "thread:v69:bad-ps", projectId: pid, worktreePath: null },
          messages: [{ id: "msg-ps-bad", role: "assistant", text: "远端", createdAt: { epochMilliseconds: 1797775204711 } }],
          providerSessions: [
            { cwd: "../rel", workspaceRoot: "foo/bar" },
            { cwd: "/Users/mac/../secret", workspaceRoot: "/Users/mac/bad\x00path" },
            null,
          ],
          runs: [{ status: "completed" }],
          full: true,
        },
      };
    }
    if (tag === "projects.readFile") { badReadCwds.push(payload.cwd); return { ok: true, value: { contents: "" } }; }
    return { ok: false };
  };
  v63BindRoute(hBad, "thread:v69:bad-ps");
  hBad.instance = await mountPlugin(hBad);
  t.after(() => hBad.instance.dispose());
  await flushRpc();
  deep(badReadCwds, [], "malicious providerSessions paths must be rejected");
});

// ---- V70: Scheme A right-dock full-height wide window + 2.5D Claude mascot ----
function v70AttachCssVarStyle(el) {
  const vars = new Map();
  el.style = {
    width: "",
    left: "",
    top: "",
    setProperty(k, v) { vars.set(String(k), String(v)); },
    getPropertyValue(k) { return vars.get(String(k)) ?? ""; },
    removeProperty(k) { vars.delete(String(k)); },
  };
  return el;
}

test("V70-01: right-dock full-height wide window, zero occlusion, adaptive stacked/dual switch, narrow above fallback, and /settings retention", async t => {
  const h = createHarness();
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081;
  h.window.innerHeight = 1024;
  h.document.defaultView = h.window;
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());

  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {});
  await sleep(30);

  openBubble(h);
  await sleep(30);
  const host = h.document.getElementById("t3-comp-mascot-host");
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(host && root, "host and bubble root mounted");
  eq(host.dataset.bubblePlacement, "right");
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "516px");
  ok(root.classList.contains("is-right-dock"), "wide desktop uses is-right-dock");
  ok(root.classList.contains("is-stacked"), "516px right dock stacks vertically");
  ok(!root.classList.contains("is-above-mascot"), "right dock does not use above fallback");

  const css = cssOf(h);
  const mascotBtnRule = css.match(/(?:^|\n)\.t3-comp-mascot-btn\{([^}]*)\}/)?.[1] ?? "";
  includes(mascotBtnRule, "z-index:40", "display:flex", "align-items:flex-end", "justify-content:center");
  includes(css, ".t3-comp-bubble.is-wide.is-right-dock{", ".t3-comp-bubble.is-wide.is-above-mascot{", ".t3-comp-bubble.is-right-dock.is-stacked");

  // Mascot button stays clickable to close and reopen.
  const mascotBtn = host.querySelector(".t3-comp-mascot-btn");
  mascotBtn.dispatch("click", { target: mascotBtn });
  await sleep(20);
  eq(bubble(h).querySelector(".t3-comp-bubble"), null, "clicking mascot closes bubble");
  mascotBtn.dispatch("click", { target: mascotBtn });
  await sleep(30);
  const reopened = bubble(h).querySelector(".t3-comp-bubble");
  ok(reopened && reopened.classList.contains("is-right-dock") && reopened.classList.contains("is-stacked"), "reopening restores right-dock stacked classes");

  // Dragging wider past 700px switches to dual-column layout.
  const handle = reopened.querySelector(".t3-comp-resize-handle");
  ok(handle, "resize handle present");
  reopened._rect.width = 516;
  handle.dispatch("pointerdown", { clientX: 600, pointerId: 70, preventDefault() {} });
  handle.dispatch("pointermove", { clientX: 356 });
  eq(reopened.style.width, "760px");
  ok(!reopened.classList.contains("is-stacked"), "dragging >= 700px removes is-stacked");
  handle.dispatch("pointerup", { pointerId: 70 });

  // Reset inline width and simulate collapsing T3 right sidebar / wider viewport (>= 700px avail).
  reopened.style.width = "";
  h.window.innerWidth = 2400;
  h.fireWindow("resize", {});
  await sleep(30);
  eq(host.dataset.bubblePlacement, "right");
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "835px");
  ok(reopened.classList.contains("is-right-dock") && !reopened.classList.contains("is-stacked"), "rightAvail >= 700px restores dual-column");

  // Navigate to /settings (no composer) -> keep open right-dock bubble steady.
  h.window.location.pathname = "/settings";
  m.shell.remove();
  h.fireWindow("resize", {});
  await sleep(30);
  eq(host.hidden, false, "bubble host stays visible on /settings");
  eq(host.dataset.bubblePlacement, "right", "placement preserved on /settings");
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "835px", "right width preserved on /settings");
  ok(reopened.classList.contains("is-right-dock"), "is-right-dock preserved on /settings");

  // Back to chat route with narrow viewport -> above-mascot fallback strictly above mascot head.
  h.window.location.pathname = "/chat/thread-1";
  const m2 = h.mountComposer();
  m2.shell._rect = { width: 600, height: 80, top: 500, right: 900, bottom: 580, left: 300, x: 300, y: 500 };
  h.window.innerWidth = 1100;
  h.window.innerHeight = 900;
  h.fireWindow("resize", {});
  await sleep(30);
  eq(host.dataset.bubblePlacement, "above");
  ok(reopened.classList.contains("is-above-mascot"), "narrow viewport applies is-above-mascot");
  ok(!reopened.classList.contains("is-right-dock"), "narrow viewport clears is-right-dock");
  ok(!reopened.classList.contains("is-stacked"), "narrow viewport clears is-stacked");
  const hostTop = Number.parseFloat(host.style.top);
  const aboveBottom = Number.parseFloat(host.style.getPropertyValue("--t3-comp-above-bottom"));
  ok(aboveBottom > 900 - hostTop, `above bottom ${aboveBottom} must exceed vh - hostTop ${900 - hostTop}`);
});

test("V70-02: 2.5D Claude mascot embeds webp body, removes crispEdges, keeps tokens/feet/badges and GPU motion guards", async () => {
  const h = await mounted();
  const svg = h.hooks.renderClaudePixelSvg("complete", true);
  includes(svg, "data:image/webp", "t3-comp-claude-blink", "t3-comp-claude-body", "#d97757", "#e6896b", "#b85a3d", 'stroke="#18181b"');
  excludes(svg, 'shape-rendering="crispEdges"', "#8a3f27", "<span");
  eq(svg.match(/t3-comp-claude-foot/g)?.length, 4);
  assert.doesNotMatch(svg, /https?:\/\//);
  const vb = svg.match(/viewBox="(\d+)\s+(\d+)\s+(\d+)\s+(\d+)"/);
  ok(vb && Number(vb[3]) > Number(vb[4]), "2.5D claude svg remains wide");
  for (const [state, token] of [["missing_items", ">!</text>"], ["waiting_user", ">?</text>"], ["checking", "t3-comp-think-dot"], ["running", "t3-comp-think-dot"], ["verifying", "t3-comp-think-dot"]]) {
    includes(h.hooks.renderClaudePixelSvg(state, true), token);
  }
  const idleSvg = h.hooks.renderClaudePixelSvg("idle", true);
  excludes(idleSvg, "#fb7185", 'fill="#ffffff"', 'rx="2.7"');
  includes(idleSvg, 'width="5.5" height="12.1" rx="1.2"');
  const css = cssOf(h);
  includes(css, ".t3-comp-claude-blink", ".t3-comp-lively .t3-comp-claude-body", "t3-comp-claude-breathe", "t3-comp-claude-blink", ".t3-comp-bubble.is-right-dock.is-stacked .t3-comp-nav{gap:2px;overflow-x:auto;scrollbar-width:none}");
  const motionOff = css.match(/\.t3-comp-motion-off[^{]*\{animation:none!important\}/g)?.join("\n") ?? "";
  includes(motionOff, ".t3-comp-claude-body", ".t3-comp-claude-blink");
  const reduced = css.match(/@media \(prefers-reduced-motion:reduce\)\{[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reduced, ".t3-comp-mascot-host *");
});

test("V70-03: right-dock stacked topbar exposes discoverable close button that closes the bubble", async t => {
  const h = createHarness();
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081;
  h.window.innerHeight = 1024;
  h.document.defaultView = h.window;
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());

  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {});
  await sleep(30);
  openBubble(h);
  await sleep(30);
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root && root.classList.contains("is-right-dock") && root.classList.contains("is-stacked"), "stacked right-dock active");
  const closeBtn = root.querySelector('[data-bubble-action="close"]');
  ok(closeBtn, "close button discoverable inside topbar");
  const css = cssOf(h);
  includes(css, '.t3-comp-icon-btn[data-bubble-action="close"]{');
  bubble(h).dispatch("click", { target: closeBtn });
  await sleep(20);
  eq(bubble(h).querySelector(".t3-comp-bubble"), null, "clicking close button closes right-dock bubble");
});

// ---- V71: HD 2.5D Claude 3D joints + 2-mode x 3-form companion layout ----
test("V71-01: HD 2.5D Claude uses 4-layer 3D stage, 7 clipPath joints, 8 3D animations, motion guards, and 3-click dance cleanup", async t => {
  const h = await mounted();
  const idle = h.hooks.renderClaudePixelSvg("idle", true);
  includes(idle,
    "t3-comp-claude-stage", "t3-comp-claude-shadow", "t3-comp-claude-perch", "t3-comp-claude-actor",
    "t3-comp-claude-svg", "t3-comp-claude-body", "t3-comp-claude-torso",
    "t3-comp-claude-leg-a", "t3-comp-claude-leg-b", "t3-comp-claude-arm-l", "t3-comp-claude-arm-r",
    "t3-comp-claude-eyes", "t3-comp-claude-blink", "t3-comp-claude-happy-eyes",
    "t3c-cp-l1", "t3c-cp-l2", "t3c-cp-l3", "t3c-cp-l4", "t3c-cp-al", "t3c-cp-ar", "t3c-cp-torso",
    'width="5.5" height="12.1" rx="1.2"', "data:image/webp", "#d97757", "#e6896b", "#b85a3d"
  );
  excludes(idle, "<span", "#fb7185", 'fill="#ffffff"', 'rx="2.7"', 'shape-rendering="crispEdges"', "#8a3f27");
  eq(idle.match(/t3-comp-claude-foot/g)?.length, 4);
  eq(idle.match(/<image /g)?.length, 7, "7 clipped raster layers (4 legs + 2 arms + torso)");
  const shadowPart = idle.split("t3-comp-claude-actor")[0];
  eq(shadowPart.match(/t3-comp-claude-foot/g)?.length, 4, "all 4 feet stay on ground shadow plane");
  includes(h.hooks.renderClaudePixelSvg("complete", true), "t3-comp-claude-sheen", "rgba(255,255,255,0.42)");
  includes(h.hooks.renderClaudePixelSvg("checking", true), "t3-comp-think-pulse");
  includes(h.hooks.renderClaudePixelSvg("waiting_user", true), ">?</text>", "#7c3aed");
  includes(h.hooks.renderClaudePixelSvg("missing_items", true), ">!</text>", "#b45309");

  const css = cssOf(h);
  const claudeSvgRule = css.match(/\.t3-comp-claude-svg\{([^}]*)\}/)?.[1] ?? "";
  includes(claudeSvgRule, "width:68px", "height:50px", "margin-bottom:10px", "overflow:visible");
  const claudeStageRule = css.match(/\.t3-comp-claude-stage\{([^}]*)\}/)?.[1] ?? "";
  includes(claudeStageRule, "width:54px", "height:40px", "margin-bottom:11px");
  const claudeActorRule = css.match(/\.t3-comp-claude-shadow,\.t3-comp-claude-actor\{([^}]*)\}/)?.[1] ?? "";
  includes(claudeActorRule, "width:54px", "height:40px");
  includes(css,
    ".t3-comp-claude-stage .t3-comp-claude-svg,.t3-comp-claude-stage .t3-comp-claude-shadow{width:54px;height:40px;margin-bottom:0}",
    "perspective:380px", "transform-style:preserve-3d", "transform-box:view-box",
    "t3-comp-claude-idle-3d", ":hover .t3-comp-claude-actor", "t3-comp-claude-poke-3d",
    "t3-comp-claude-dance", "t3-comp-claude-sheen", "t3-comp-think-pulse",
    ".t3-comp-lively.t3-comp-state-waiting_user .t3-comp-claude-actor",
    ".t3-comp-lively.t3-comp-state-warning .t3-comp-claude-actor",
    ".t3-comp-lively.t3-comp-state-complete .t3-comp-claude-actor"
  );
  excludes(css, "fx-spark", "spark-pop");
  const motionOff = css.match(/\.t3-comp-motion-off[^{]*\{animation:none!important\}/g)?.join("\n") ?? "";
  for (const sel of [
    ".t3-comp-claude-stage", ".t3-comp-claude-actor", ".t3-comp-claude-shadow",
    ".t3-comp-claude-body", ".t3-comp-claude-blink", ".t3-comp-claude-arm-l",
    ".t3-comp-claude-arm-r", ".t3-comp-claude-leg-a", ".t3-comp-claude-leg-b",
    ".t3-comp-claude-eyes", ".t3-comp-claude-sheen", ".t3-comp-think-pulse",
  ]) {
    includes(motionOff, sel);
  }
  const reduced = css.match(/@media \(prefers-reduced-motion:reduce\)\{[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reduced, ".t3-comp-mascot-host *", ".t3-comp-claude-actor");
  excludes(css, ".t3-comp-lively.t3-comp-state-warning .t3-comp-claude-arm-r{animation:t3-comp-wave-pulse");

  // 3 rapid clicks trigger dance egg; switching back to muse-3d cancels timers and class cleanly.
  h.mountComposer();
  await change(h, "Skin", "claude-pixel"); await sleep(20);
  const host = h.document.getElementById("t3-comp-mascot-host");
  const btn = host.querySelector(".t3-comp-mascot-btn");
  ok(btn && host.classList.contains("t3-comp-skin-claude"));
  btn.dispatch("click", { target: btn });
  btn.dispatch("click", { target: btn });
  btn.dispatch("click", { target: btn });
  await sleep(30);
  ok(host.classList.contains("t3-comp-claude-dance"), "3 rapid clicks add dance class");
  await change(h, "Skin", "muse-3d"); await sleep(30);
  eq(host.classList.contains("t3-comp-claude-dance"), false, "skin switch clears dance class");
  eq(host.classList.contains("t3-comp-poke"), false, "skin switch clears poke class");
  t.after(() => { try { h.instance?.dispose(); } catch {} });
});

test("V71-02: layout form switcher (suggest/single/dual) persists in localStorage, survives reset, and auto-expands suggest on settings or ask", async t => {
  const store = new Map();
  const h = createHarness();
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.localStorage = {
    getItem: k => store.has(k) ? store.get(k) : null,
    setItem: (k, v) => { store.set(k, String(v)); },
    removeItem: k => { store.delete(k); },
  };
  h.window.innerWidth = 2081;
  h.window.innerHeight = 1024;
  h.document.defaultView = h.window;
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());

  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {});
  await sleep(30);
  openBubble(h); await sleep(30);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root.classList.contains("is-right-dock") && root.classList.contains("is-stacked") && root.classList.contains("is-form-single"), "adaptive <700px defaults to single");
  const topSlot = root.querySelector(".t3-comp-topbar-slot");
  ok(topSlot && topSlot.innerHTML.includes('class="t3-comp-form-seg"'), "topbar layout form switcher present");
  const formBtns = () => topSlot.querySelectorAll('[data-bubble-action="layout-form"]');
  deep(formBtns().map(el => el.getAttribute("data-form")), ["suggest", "single"]);
  eq(formBtns().find(el => el.getAttribute("data-form") === "single").getAttribute("aria-pressed"), "true");

  // Legacy stored "dual" keeps is-form-dual CSS compatibility and highlights 宽 (single).
  store.set("t3-comp-layout-form-v1", "dual");
  const hLeg = createHarness();
  const origLeg = hLeg.document.createElement.bind(hLeg.document);
  hLeg.document.createElement = tag => v70AttachCssVarStyle(origLeg(tag));
  hLeg.window.localStorage = { getItem: k => store.has(k) ? store.get(k) : null, setItem: (k, v) => { store.set(k, String(v)); }, removeItem: k => { store.delete(k); } };
  hLeg.window.innerWidth = 2081; hLeg.window.innerHeight = 1024; hLeg.document.defaultView = hLeg.window;
  hLeg.instance = await mountPlugin(hLeg); t.after(() => hLeg.instance.dispose());
  const ml = hLeg.mountComposer();
  ml.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  hLeg.fireWindow("resize", {}); await sleep(30);
  openBubble(hLeg); await sleep(30);
  const rootLeg = bubble(hLeg).querySelector(".t3-comp-bubble");
  ok(rootLeg.classList.contains("is-form-dual") && !rootLeg.classList.contains("is-stacked"), "legacy dual persists without crash");
  eq(rootLeg.querySelector(".t3-comp-form-seg").querySelector('[data-form="single"]').getAttribute("aria-pressed"), "true", "legacy dual highlights 宽");
  store.set("t3-comp-layout-form-v1", "single");
  const root2 = bubble(h).querySelector(".t3-comp-bubble");

  // Switch to suggest -> compact box with expand button.
  bubble(h).dispatch("click", { target: root2.querySelectorAll('[data-bubble-action="layout-form"]').find(el => el.getAttribute("data-form") === "suggest") });
  await sleep(20);
  eq(store.get("t3-comp-layout-form-v1"), "suggest");
  ok(root2.classList.contains("is-form-suggest") && !root2.classList.contains("is-stacked") && !root2.classList.contains("is-form-single") && !root2.classList.contains("is-form-dual"));
  ok(root2.querySelector(".t3-comp-suggest-expand"), "suggest box exposes expand button");

  // Opening settings while in suggest auto-switches to single.
  navPage(h, "settings"); await flushRpc();
  ok(root2.classList.contains("is-form-single") && root2.classList.contains("is-board-open"), "settings auto-switches suggest -> single");

  // Back to suggest + chat, sending a question auto-switches to single.
  navPage(h, "chat"); await flushRpc();
  bubble(h).dispatch("click", { target: root2.querySelectorAll('[data-bubble-action="layout-form"]').find(el => el.getAttribute("data-form") === "suggest") });
  await sleep(20);
  ok(root2.classList.contains("is-form-suggest"));
  setBubbleInput(h, "帮我看看进度");
  bubbleAction(h, "bubble-ask"); await flushRpc();
  ok(root2.classList.contains("is-form-single"), "asking from suggest auto-switches to single");

  // Adaptive dual on first open (no saved layoutForm, rightAvail >= 700) highlights 'dual' immediately.
  store.clear();
  const hDual = createHarness();
  const origCreateDual = hDual.document.createElement.bind(hDual.document);
  hDual.document.createElement = tag => v70AttachCssVarStyle(origCreateDual(tag));
  hDual.window.localStorage = { getItem: k => store.has(k) ? store.get(k) : null, setItem: (k, v) => { store.set(k, String(v)); }, removeItem: k => { store.delete(k); } };
  hDual.window.innerWidth = 2400; hDual.window.innerHeight = 1024; hDual.document.defaultView = hDual.window;
  hDual.instance = await mountPlugin(hDual); t.after(() => hDual.instance.dispose());
  const md = hDual.mountComposer();
  md.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  hDual.fireWindow("resize", {}); await sleep(30);
  openBubble(hDual); await sleep(30);
  const dRoot = bubble(hDual).querySelector(".t3-comp-bubble");
  ok(dRoot.classList.contains("is-form-dual") && !dRoot.classList.contains("is-stacked"), "adaptive >=700px uses dual");
  eq(dRoot.querySelector(".t3-comp-form-seg").querySelector('[data-form="single"]').getAttribute("aria-pressed"), "true", "宽 button highlighted on adaptive dual");

  // BLOCK #2: Switching layoutForm clears dragged inline root.style.width.
  for (const nextForm of ["suggest", "single"]) {
    dRoot.style.width = "760px";
    bubble(hDual).dispatch("click", { target: dRoot.querySelector(".t3-comp-form-seg").querySelectorAll('[data-bubble-action="layout-form"]').find(el => el.getAttribute("data-form") === nextForm) });
    await sleep(20);
    eq(dRoot.style.width, "", `switching to ${nextForm} clears inline width`);
  }

  // BLOCK #3: above-mascot adaptive default highlights 'dual' (matches rendered 2-col grid); explicit 'single' uses full stacked rules.
  store.clear();
  const hNarrow = createHarness();
  const origCreateN = hNarrow.document.createElement.bind(hNarrow.document);
  hNarrow.document.createElement = tag => v70AttachCssVarStyle(origCreateN(tag));
  hNarrow.window.localStorage = { getItem: k => store.has(k) ? store.get(k) : null, setItem: (k, v) => { store.set(k, String(v)); }, removeItem: k => { store.delete(k); } };
  hNarrow.window.innerWidth = 1100; hNarrow.window.innerHeight = 900; hNarrow.document.defaultView = hNarrow.window;
  hNarrow.instance = await mountPlugin(hNarrow); t.after(() => hNarrow.instance.dispose());
  const mn = hNarrow.mountComposer();
  mn.shell._rect = { width: 600, height: 80, top: 500, right: 900, bottom: 580, left: 300, x: 300, y: 500 };
  hNarrow.fireWindow("resize", {}); await sleep(30);
  openBubble(hNarrow); await sleep(30);
  const nRoot = bubble(hNarrow).querySelector(".t3-comp-bubble");
  ok(nRoot.classList.contains("is-above-mascot") && nRoot.classList.contains("is-form-dual") && !nRoot.classList.contains("is-stacked"), "above-mascot adaptive defaults to dual");
  eq(nRoot.querySelector(".t3-comp-form-seg").querySelector('[data-form="single"]').getAttribute("aria-pressed"), "true", "above-mascot adaptive highlights 宽");

  // NOTE #3: rephrasing a draft while in suggest auto-switches to single so loading/error remain visible.
  const hRew = createHarness({ rpcHandler(a, p) {
    if (a === "companion:analyze") return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "给你一个建议草稿", suggested_reply: "先修这个小问题", refs: [] } };
    if (a === "companion:rewrite") return { ok: true, analysis: { schema_version: 3, verdict: "complete", text: "重写完成", suggested_reply: "改写后的草稿", refs: [] } };
    return defaultRpc(a, p);
  } });
  const rewStore = new Map([["t3-comp-layout-form-v1", "suggest"]]);
  const origCreateR = hRew.document.createElement.bind(hRew.document);
  hRew.document.createElement = tag => v70AttachCssVarStyle(origCreateR(tag));
  hRew.window.localStorage = { getItem: k => rewStore.has(k) ? rewStore.get(k) : null, setItem: (k, v) => { rewStore.set(k, String(v)); }, removeItem: k => { rewStore.delete(k); } };
  hRew.window.innerWidth = 2081; hRew.window.innerHeight = 1024; hRew.document.defaultView = hRew.window;
  hRew.instance = await mountPlugin(hRew); t.after(() => hRew.instance.dispose());
  const mr = hRew.mountComposer();
  mr.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  hRew.fireWindow("resize", {}); await sleep(30);
  click(hRew, "analyze"); await flushRpc();
  if (!bubble(hRew).querySelector(".t3-comp-bubble")) { openBubble(hRew); await sleep(30); }
  const rRoot = bubble(hRew).querySelector(".t3-comp-bubble");
  ok(rRoot.classList.contains("is-form-suggest"), "rew start in suggest");
  const rephraseBtn = rRoot.querySelector('[data-bubble-action="current-rephrase-draft"]') ?? rRoot.querySelector('[data-bubble-action="history-rephrase-draft"]');
  ok(rephraseBtn, "rephrase button rendered in suggest tray");
  bubble(hRew).dispatch("click", { target: rephraseBtn }); await flushRpc();
  ok(rRoot.classList.contains("is-form-single"), "rephrase from suggest auto-switches to single");
  eq(rewStore.get("t3-comp-layout-form-v1"), "single");
});

test("V71-03: calm tray folds into compact 36px green bar in single mode, toggles cleanly, and keeps pane-chat unhidden", async t => {
  const h = createHarness();
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081;
  h.window.innerHeight = 1024;
  h.document.defaultView = h.window;
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());

  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {});
  await sleep(30);
  openBubble(h); await sleep(30);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  const tray = root.querySelector(".t3-comp-pane-tray");
  const chat = root.querySelector(".t3-comp-pane-chat");
  ok(root.classList.contains("is-tray-calm"), "calm single-column starts folded");
  eq(chat.hidden, false, "pane-chat stays unhidden");
  includes(tray.innerHTML, "建议与草稿", "平稳", "主会话运转平稳", "t3-comp-tray-calm-inline");
  const toggleBtn = tray.querySelector('[data-bubble-action="tray-toggle"]');
  ok(toggleBtn, "calm tray exposes toggle button");
  eq(toggleBtn.getAttribute("aria-expanded"), "false");

  bubble(h).dispatch("click", { target: toggleBtn }); await sleep(20);
  eq(root.classList.contains("is-tray-calm"), false, "toggle expands calm tray");
  eq(tray.querySelector('[data-bubble-action="tray-toggle"]').getAttribute("aria-expanded"), "true");

  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="tray-toggle"]') }); await sleep(20);
  ok(root.classList.contains("is-tray-calm"), "second toggle folds calm tray back");

  navPage(h, "settings"); await flushRpc();
  eq(chat.hidden, false, "pane-chat stays unhidden even when board open in single mode");
  const css = cssOf(h);
  includes(css,
    "height:36px", "max-height:36px",
    ".t3-comp-bubble.is-form-suggest", ".t3-comp-bubble.is-wide.is-form-single", ".t3-comp-bubble.is-wide.is-right-dock.is-form-dual",
    ".t3-comp-bubble.is-right-dock.is-stacked.is-board-open .t3-comp-pane-chat,.t3-comp-bubble.is-form-single.is-board-open .t3-comp-pane-chat{flex:0 0 auto;min-height:0;border-right:0}",
    ".t3-comp-bubble.is-form-single .t3-comp-tray-toggle,.t3-comp-bubble.is-right-dock.is-stacked .t3-comp-tray-toggle{display:inline-flex}",
    ".t3-comp-bubble.is-form-single:not(.is-board-open) .t3-comp-pane-tray{order:-1;flex:0 1 auto;min-height:0;max-height:min(42%,260px);overflow:hidden;border-bottom:1px solid var(--t3-comp-border)}",
    ".t3-comp-bubble.is-right-dock.is-stacked .t3-comp-nav{gap:2px;overflow-x:auto;scrollbar-width:none}"
  );
  excludes(css, "flex:1 1 44%", "min-height:210px", "flex:1 1 56%");
  const toggleRule = css.match(/\.t3-comp-tray-toggle\{([^}]*)\}/)?.[1] ?? "";
  includes(toggleRule, "display:none");
});

// ---- V72: Borderless 4-direction radial fan strip + smooth alternate Claude animations ----
test("V72-01: narrowTabDirections hygiene, local+remote fan strip hydration, borderless 4-ray angles, XSS guard, and Tab ghost coexistence", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 5, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: 5, text: "默认 Tab 灰字预测",
          directions: [
            { tag: "推进", tone: "green", label: "补全 <script>alert(1)</script> 单测", prompt: "补全单元测试并跑绿" },
            { tag: "", tone: "bad-tone", label: "收口样式细节", prompt: "收口扇形条样式细节" },
            { label: "重复项", prompt: "补全单元测试并跑绿" },
            { label: "探讨下一步方案", prompt: "评估下一步演进方案" },
            { label: "土豆姐视角复核", prompt: "请土豆姐复核边界" },
            { label: "超出上限第五条", prompt: "第五条不应渲染" },
            { label: "缺少 prompt", prompt: "   " },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  const m = h.mountComposer();
  m.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());

  // Pure narrower checks.
  ok(typeof h.hooks.narrowTabDirections === "function", "narrowTabDirections exported on hooks");
  const norm = h.hooks.narrowTabDirections([
    { label: "A", prompt: "pA", tone: "invalid" },
    { label: "Dup", prompt: " pA " },
    { label: "B", prompt: "pB", tag: "自定义", tone: "blue" },
    { label: "C", prompt: "pC" },
    { label: "D", prompt: "pD" },
    { label: "E", prompt: "pE" },
    { label: "", prompt: "pEmpty" },
  ]);
  eq(norm.length, 4, "capped at 4 unique valid directions");
  deep(Array.from(norm, x => [x.tag, x.tone, x.prompt]), [["推进", "green", "pA"], ["自定义", "blue", "pB"], ["探讨", "blue", "pC"], ["土豆姐", "purple", "pD"]]);
  const explicitPurple = h.hooks.narrowTabDirections([{ tag: "专席", tone: "purple", label: "P", prompt: "pPurple" }]);
  deep(Array.from(explicitPurple, x => [x.tag, x.tone, x.prompt]), [["专席", "purple", "pPurple"]]);

  // Assertion C:脱敏占位符纵深防御过滤（tag/label/prompt 任一命中即丢弃）。
  const filtered = h.hooks.narrowTabDirections([
    { tag: "{{BIZ_TERM_0123456789abcdef}}", tone: "green", label: "正常标题", prompt: "正常提示" },
    { tag: "推进", tone: "green", label: "包含 {{BIZ_TERM_0123456789abcdef}} 术语", prompt: "安全指令" },
    { tag: "优化", tone: "amber", label: "安全标题", prompt: "请处理 {{CUSTOM_0123456789ABCDEF}} 参数" },
    { tag: "探讨", tone: "blue", label: "保留安全项", prompt: "继续推进单元测试" },
  ]);
  deep(Array.from(filtered, x => [x.tag, x.label, x.prompt]), [["探讨", "保留安全项", "继续推进单元测试"]]);

  h.fireWindow("resize", {});
  await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  ok(fanHost, "fan host mounted inside mascot host");
  eq(fanHost.hidden, false, "fan strip visible when bubble closed and right space >= 164px");
  const items = fanHost.querySelectorAll(".t3-comp-fan-item");
  eq(items.length, 4, "renders exactly 4 fan items");
  const raysEl = fanHost.querySelector(".t3-comp-fan-rays");
  ok(raysEl, "dashed SVG rays rendered");
  eq((raysEl.innerHTML.match(/class="t3-comp-fan-ray\s/g) || []).length, 4, "renders exactly 4 SVG rays");
  ok(items[3].classList.contains("is-tone-purple"), "4th item defaults to is-tone-purple");
  eq(items[3].getAttribute("data-fan-idx"), "3", "4th item has data-fan-idx=3");
  includes(items[3].innerHTML, "土豆姐", "土豆姐视角复核");
  includes(raysEl.innerHTML, 'class="t3-comp-fan-ray is-tone-purple"', 'data-ray-idx="3"');
  excludes(fanHost.innerHTML, "第五条不应渲染", "超出上限第五条");
  excludes(fanHost.innerHTML, "<script>", "XSS escaped in fan strip");
  includes(fanHost.innerHTML, "&lt;script&gt;", "收口样式细节", "探讨下一步方案", "土豆姐", "t3-comp-fan-dismiss");
  const ghost = h.document.getElementById("t3-hud-prompt-ghost");
  ok(ghost && ghost.textContent.includes("默认 Tab 灰字预测"), "main composer Tab ghost coexists");

  // idx=3 hover / focus / pointerleave / focusout linkage with data-fan-aim="3" and data-hover-idx="3".
  const stack = fanHost.querySelector(".t3-comp-fan-stack");
  fanHost.dispatch("pointerover", { target: items[3] });
  eq(host.getAttribute("data-fan-aim"), "3", "hover idx=3 sets data-fan-aim=3");
  eq(stack.getAttribute("data-hover-idx"), "3", "hover idx=3 sets stack data-hover-idx=3");
  eq(fanHost.getAttribute("data-hover-idx"), "3", "hover idx=3 sets host data-hover-idx=3");
  fanHost.dispatch("pointerleave", { target: fanHost });
  eq(host.getAttribute("data-fan-aim"), null, "pointerleave clears data-fan-aim");
  eq(stack.getAttribute("data-hover-idx"), null, "pointerleave clears stack data-hover-idx");
  fanHost.dispatch("focusin", { target: items[3] });
  eq(host.getAttribute("data-fan-aim"), "3", "focusin idx=3 sets data-fan-aim=3");
  eq(stack.getAttribute("data-hover-idx"), "3", "focusin idx=3 sets stack data-hover-idx=3");
  fanHost.dispatch("focusout", { target: items[3], relatedTarget: null });
  eq(host.getAttribute("data-fan-aim"), null, "focusout clears data-fan-aim");

  // idx=3 click, Enter, and Space fill composer without sending.
  fanHost.dispatch("click", { target: items[3] }); await sleep(20);
  eq(m.calls.dispatch.length, 1, "idx=3 click fills composer once");
  eq(m.calls.dispatch[0].text, "请土豆姐复核边界");
  eq(fanHost.hidden, true, "fan hides after idx=3 click fill");

  const makeIdx3Harness = (seqNum, dirs, riskAlert = null) => {
    const ih = createHarness({ rpcHandler(a, p) {
      if (a === "companion:thread:state") {
        return {
          ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
          sync: { sequence: seqNum, state: "idle", changed: 1, blocked: 0 },
          riskAlert,
          tabSuggestion: { sequence: seqNum, text: "默认 Tab", ...(dirs !== undefined ? { directions: dirs } : {}) },
        };
      }
      return defaultRpc(a, p);
    } });
    const origCr = ih.document.createElement.bind(ih.document);
    ih.document.createElement = tag => v70AttachCssVarStyle(origCr(tag));
    ih.window.innerWidth = 1920; ih.window.innerHeight = 1024; ih.document.defaultView = ih.window;
    const im = ih.mountComposer();
    im.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
    return { ih, im };
  };
  const fourDirs = [
    { tag: "推进", tone: "green", label: "一", prompt: "p1" },
    { tag: "优化", tone: "amber", label: "二", prompt: "p2" },
    { tag: "探讨", tone: "blue", label: "三", prompt: "p3" },
    { label: "四", prompt: "p4-potato" },
  ];
  for (const key of ["Enter", " "]) {
    const { ih, im } = makeIdx3Harness(20, fourDirs);
    ih.instance = await mountPlugin(ih); t.after(() => ih.instance.dispose());
    ih.fireWindow("resize", {}); await flushRpc(); await sleep(30);
    const f = ih.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
    const fourth = f.querySelectorAll(".t3-comp-fan-item")[3];
    ok(fourth && fourth.classList.contains("is-tone-purple"), "4th item ready for keyboard fill");
    f.dispatch("keydown", { key, target: fourth, isComposing: false }); await sleep(20);
    eq(im.calls.dispatch.length, 1, `idx=3 keydown ${JSON.stringify(key)} fills once`);
    eq(im.calls.dispatch[0].text, "p4-potato");
    eq(f.hidden, true, `fan hides after idx=3 ${JSON.stringify(key)} fill`);
  }

  // Backward compatibility: no directions -> fan hidden; 1/2/3 directions keep exact count.
  for (const count of [0, 1, 2, 3]) {
    const { ih } = makeIdx3Harness(30 + count, count === 0 ? undefined : fourDirs.slice(0, count));
    ih.instance = await mountPlugin(ih); t.after(() => ih.instance.dispose());
    ih.fireWindow("resize", {}); await flushRpc(); await sleep(30);
    const f = ih.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
    eq(f.hidden, count === 0, `compat count=${count} hidden=${count === 0}`);
    if (count > 0) {
      eq(f.querySelectorAll(".t3-comp-fan-item").length, count, `compat renders ${count} items`);
      const cRays = f.querySelector(".t3-comp-fan-rays");
      eq((cRays.innerHTML.match(/class="t3-comp-fan-ray\s/g) || []).length, count, `compat renders ${count} rays`);
    }
  }

  // riskAlert.options >= 2 remains capped at 3 even when 4 options are present.
  const risk4 = {
    sequence: 40, fingerprint: "fp-risk-cap-3", boundarySummary: "测试4选3上限", question: "选哪个方案？", createdAtMs: Date.now(),
    options: [
      { id: "a", label: "选项一", summary: "s1", recommended: true },
      { id: "b", label: "选项二", summary: "s2" },
      { id: "c", label: "选项三", summary: "s3" },
      { id: "d", label: "选项四", summary: "s4" },
    ],
  };
  const { ih: rhRisk } = makeIdx3Harness(40, fourDirs, risk4);
  rhRisk.instance = await mountPlugin(rhRisk); t.after(() => rhRisk.instance.dispose());
  rhRisk.fireWindow("resize", {}); await flushRpc(); await sleep(30);
  if (bubble(rhRisk).querySelector(".t3-comp-bubble")) {
    bubble(rhRisk).dispatch("click", { target: bubble(rhRisk).querySelector('[data-bubble-action="close"]') }); await sleep(20);
  }
  const riskFan = rhRisk.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(riskFan.hidden, false, "riskAlert fan visible");
  eq(riskFan.querySelectorAll(".t3-comp-fan-item").length, 3, "riskAlert remains capped at 3 items");
  excludes(riskFan.innerHTML, "选项四", "土豆姐");

  const css = cssOf(h);
  includes(css,
    ".t3-comp-fan-item[data-fan-idx=\"0\"]{transform:rotate(-11.5deg)}",
    ".t3-comp-fan-item[data-fan-idx=\"1\"]{transform:rotate(-5.5deg)}",
    ".t3-comp-fan-item[data-fan-idx=\"2\"]{transform:rotate(-0.5deg)}",
    ".t3-comp-fan-item[data-fan-idx=\"3\"]{transform:rotate(4.5deg)}",
    ".t3-comp-fan-item.is-tone-purple{--fan-tone:#a855f7}",
    ".t3-comp-fan-ray.is-tone-purple{stroke:#a855f7}",
    ".t3-comp-fan-item.is-tone-purple .t3-comp-fan-dot{background:#a855f7}",
    ".t3-comp-fan-item.is-tone-purple:hover,.t3-comp-fan-item.is-tone-purple:focus-visible{border-color:rgba(168,85,247,.55)}",
    "--step-x:30px",
    ".t3-comp-fan-rays", "stroke-dasharray:3 3",
    "#t3-comp-mascot-host[data-fan-aim=\"0\"]", "#t3-comp-mascot-host[data-fan-aim=\"1\"]", "#t3-comp-mascot-host[data-fan-aim=\"2\"]", "#t3-comp-mascot-host[data-fan-aim=\"3\"]",
    "#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim=\"3\"]",
    ".t3-comp-motion-off .t3-comp-fan-item"
  );
  const reduced = css.match(/@media \(prefers-reduced-motion:reduce\)\{[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reduced, ".t3-comp-fan-item");

  // Remote mirror hydration with matching vs stale anchorMessageIdHash.
  const crypto = require("node:crypto");
  const sha = s => crypto.createHash("sha256").update(s).digest("hex");
  const pid = "proj-v72", tid = "t-v72", goodMsgId = "msg-v72-last";
  let mirrorHash = sha(goodMsgId);
  const makeRemoteFanHarness = (seqNum) => {
    const rh = createHarness({
      rpcHandler(a, p) {
        if (a === "companion:thread:reportRemoteProjection" || a === "companion:thread:state") {
          return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: seqNum, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: null, riskAlert: null };
        }
        return defaultRpc(a, p);
      },
    });
    const origCr = rh.document.createElement.bind(rh.document);
    rh.document.createElement = tag => v70AttachCssVarStyle(origCr(tag));
    rh.window.innerWidth = 1920; rh.window.innerHeight = 1024; rh.document.defaultView = rh.window;
    rh.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
      environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/srv/proj-v72" } : null;
    rh.window.__t3HudRemoteRpc = async (_e, tag, payload) => {
      if (tag === "projects.readFile" && String(payload.relativePath || "").startsWith(".t3-hub/companion/threads/")) {
        return { ok: true, value: { contents: JSON.stringify({
          schemaVersion: 1, projectId: pid, threadId: tid, blocked: false, anchorMessageIdHash: mirrorHash,
          tabSuggestion: { text: "远端默认 Tab", directions: [{ tag: "推荐", tone: "green", label: "远端方向一", prompt: "执行远端方向一" }, { tag: "优化", tone: "amber", label: "远端方向二", prompt: "执行远端方向二" }] },
        }) } };
      }
      return { ok: true, value: { contents: "" } };
    };
    v63BindRoute(rh, tid);
    v63MountFiber(rh, {
      thread: { id: tid, projectId: pid, worktreePath: null },
      messages: [{ id: goodMsgId, role: "assistant", text: "done", createdAt: { epochMilliseconds: 1700000002000 } }],
      runs: [{ status: "completed" }], runtimeRequests: [], full: true,
    });
    const rm = rh.mountComposer();
    rm.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
    return rh;
  };
  const hr = makeRemoteFanHarness(9);
  hr.instance = await mountPlugin(hr); t.after(() => hr.instance.dispose());
  await flushRpc(); await sleep(40);
  const rFan = hr.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(rFan.hidden, false, "remote mirror valid anchor shows fan strip");
  eq(rFan.querySelectorAll(".t3-comp-fan-item").length, 2, "remote mirror hydrates 2 directions");
  includes(rFan.innerHTML, "远端方向一", "远端方向二");

  // Stale anchor drops remote directions.
  mirrorHash = sha("wrong-old-msg");
  const hrStale = makeRemoteFanHarness(10);
  hrStale.instance = await mountPlugin(hrStale); t.after(() => hrStale.instance.dispose());
  await flushRpc(); await sleep(40);
  const sFan = hrStale.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(sFan.hidden, true, "stale anchor drops remote fan directions");
});

test("V72-02: fan hover 3D aim linkage, 1-click fill without send, dismiss, bubble yield, narrow space hide, and riskAlert priority", async t => {
  let seq = 5, riskAlert = null;
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: seq, state: "idle", changed: 1, blocked: 0 },
        riskAlert,
        tabSuggestion: {
          sequence: seq, text: "默认 Tab",
          directions: [
            { tag: "推进", tone: "green", label: "继续写功能", prompt: "继续实现扇形条交互" },
            { tag: "优化", tone: "amber", label: "打磨动效", prompt: "优化动画连贯性" },
            { tag: "探讨", tone: "blue", label: "确认边界", prompt: "梳理边界和风险" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());

  const m = h.mountComposer();
  m.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  h.fireWindow("resize", {});
  await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  const stack = fanHost.querySelector(".t3-comp-fan-stack");
  const items = fanHost.querySelectorAll(".t3-comp-fan-item");
  eq(fanHost.hidden, false);

  // Hover 0, 1, 2 sets data-fan-aim & data-hover-idx; pointerleave clears both.
  for (const idx of [0, 1, 2]) {
    fanHost.dispatch("pointerover", { target: items[idx] });
    eq(host.getAttribute("data-fan-aim"), String(idx), `hover sets data-fan-aim=${idx}`);
    eq(stack.getAttribute("data-hover-idx"), String(idx), `hover sets data-hover-idx=${idx}`);
  }
  fanHost.dispatch("pointerleave", { target: fanHost });
  eq(host.getAttribute("data-fan-aim"), null, "pointerleave clears data-fan-aim");
  eq(stack.getAttribute("data-hover-idx"), null, "pointerleave clears data-hover-idx");

  // Bubble open hides fan strip; closing restores immediately.
  openBubble(h); await sleep(20);
  eq(fanHost.hidden, true, "fan strip hides when bubble opens");
  const closeBtn = bubble(h).querySelector('[data-bubble-action="close"]');
  bubble(h).dispatch("click", { target: closeBtn }); await sleep(20);
  eq(fanHost.hidden, false, "fan strip restores when bubble closes");

  // Narrow right space (<164px) switches to above placement; ultra-narrow (<520px) hides; widening restores right.
  h.window.innerWidth = 1380; // rightAvail = 1380 - 1200 - 24 = 156 < 164
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "fan strip switches to above placement when rightAvail < 164px on desktop");
  eq(fanHost.getAttribute("data-fan-placement"), "above", "data-fan-placement set to above when narrow right space");
  h.window.innerWidth = 500; // vw < 520 hides
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, true, "fan strip hides when viewport width < 520px");
  h.window.innerWidth = 1920;
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "fan strip restores when rightAvail >= 164px");
  eq(fanHost.getAttribute("data-fan-placement"), "right", "data-fan-placement restores to right when widened");

  // 1-click fill fills composer directly without auto-send, suspends ghost, hides fan.
  fanHost.dispatch("click", { target: items[1] }); await sleep(20);
  eq(m.calls.dispatch.length, 1, "single click fills composer once");
  eq(m.calls.dispatch[0].text, "优化动画连贯性", "fills selected direction prompt");
  eq(bubble(h).querySelector(".t3-comp-bubble"), null, "picking fan item while closed does not pop open bubble");
  eq(fanHost.hidden, true, "fan strip hides after pick");
  eq(host.getAttribute("data-fan-aim"), null, "data-fan-aim cleared after pick");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null, "Tab ghost yields after fan pick");

  // New sequence re-enables fan strip; dismiss button skips current sequence.
  seq = 6;
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  await sleep(650); await flushRpc();
  eq(fanHost.hidden, false, "new sequence restores fan strip");
  const dismissBtn = fanHost.querySelector('[data-fan-action="dismiss"]');
  ok(dismissBtn, "dismiss × button present");
  fanHost.dispatch("click", { target: dismissBtn }); await sleep(20);
  eq(fanHost.hidden, true, "dismiss hides fan strip for current sequence");

  // Priority 1: riskAlert.options (>=2) overrides tabSuggestion.directions.
  seq = 7;
  riskAlert = {
    sequence: 7, fingerprint: "fp-v72", boundarySummary: "测试红线", question: "选哪个方案？", createdAtMs: Date.now(),
    options: [
      { id: "a", label: "保守修复", summary: "最小改动", recommended: true },
      { id: "b", label: "彻底重构", summary: "拆分模块", recommended: false },
    ],
  };
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  await sleep(650); await flushRpc();
  // Ensure bubble is closed if autoPopupOnAsk opened it.
  if (bubble(h).querySelector(".t3-comp-bubble")) {
    bubble(h).dispatch("click", { target: bubble(h).querySelector('[data-bubble-action="close"]') }); await sleep(20);
  }
  eq(fanHost.hidden, false, "riskAlert options render in fan strip");
  const rItems = fanHost.querySelectorAll(".t3-comp-fan-item");
  eq(rItems.length, 2);
  includes(fanHost.innerHTML, "推荐", "保守修复", "方案 B", "彻底重构");

  // Assertion A: attachment-guarded fill must open fallback preview bubble, keep ghost intact, and NOT lock fan strip.
  const hGuard = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 11, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: 11, text: "守卫场景 Tab 灰字",
          directions: [{ tag: "推进", tone: "green", label: "补齐回归", prompt: "补齐附件守卫回归测试" }],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCrG = hGuard.document.createElement.bind(hGuard.document);
  hGuard.document.createElement = tag => v70AttachCssVarStyle(origCrG(tag));
  hGuard.window.innerWidth = 1920; hGuard.window.innerHeight = 1024; hGuard.document.defaultView = hGuard.window;
  const mg = hGuard.mountComposer();
  mg.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  hGuard.instance = await mountPlugin(hGuard); t.after(() => hGuard.instance.dispose());
  await flushRpc(); await sleep(30);
  const gHost = hGuard.document.getElementById("t3-comp-mascot-host");
  const gFan = gHost.querySelector(".t3-comp-fan-host");
  eq(gFan.hidden, false, "fan strip visible before guarded click");
  ok(hGuard.document.getElementById("t3-hud-prompt-ghost"), "Tab ghost visible before guarded click");
  // Attach file right before clicking fan item so safeFillComposer blocks with has_attachments.
  mg.shell.appendChild(hGuard.document.createElement("div")).setAttribute("data-attachment", "1");
  gFan.dispatch("click", { target: gFan.querySelector(".t3-comp-fan-item") });
  await flushRpc(); await sleep(30);
  eq(mg.calls.dispatch.length, 0, "guarded composer must not receive paste transaction");
  const fallbackBubble = bubble(hGuard).querySelector(".t3-comp-bubble");
  ok(fallbackBubble, "guarded fan click must pop fallback draft preview bubble");
  includes(fallbackBubble.innerHTML, "补齐附件守卫回归测试");
  ok(hGuard.document.getElementById("t3-hud-prompt-ghost"), "Tab ghost must NOT be suspended when fill fails");
  eq(gFan.hidden, true, "fan strip yields while fallback bubble is open");
  bubble(hGuard).dispatch("click", { target: fallbackBubble.querySelector('[data-bubble-action="close"]') });
  await sleep(20);
  eq(gFan.hidden, false, "fan strip immediately restores after closing fallback bubble (not locked)");

  // Assertion B: clicking fan strip during isManualBusy() must NOT lock current sequence or suspend ghost.
  let releaseAsk;
  const hBusy = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 12, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: 12, text: "忙碌场景 Tab 灰字",
          directions: [{ tag: "推进", tone: "green", label: "继续推进", prompt: "忙碌后可再次点击" }],
        },
      };
    }
    if (a === "companion:analyze" && p?.automatic !== true) {
      return new Promise(resolve => { releaseAsk = () => resolve({ ok: true, analysis: { schema_version: 3, verdict: "complete", text: "侧聊完成", refs: [] } }); });
    }
    return defaultRpc(a, p);
  } });
  const origCrB = hBusy.document.createElement.bind(hBusy.document);
  hBusy.document.createElement = tag => v70AttachCssVarStyle(origCrB(tag));
  hBusy.window.innerWidth = 1920; hBusy.window.innerHeight = 1024; hBusy.document.defaultView = hBusy.window;
  const mb = hBusy.mountComposer();
  mb.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  hBusy.instance = await mountPlugin(hBusy); t.after(() => { releaseAsk?.(); hBusy.instance.dispose(); });
  await flushRpc(); await sleep(30);
  openBubble(hBusy); await sleep(20);
  setBubbleInput(hBusy, "正在问侧聊");
  bubbleAction(hBusy, "bubble-ask"); await sleep(20);
  ok(typeof releaseAsk === "function", "manual side-chat ask is inflight");
  bubble(hBusy).dispatch("click", { target: bubble(hBusy).querySelector('[data-bubble-action="close"]') });
  await sleep(20);
  const bFan = hBusy.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(bFan.hidden, false, "fan strip visible while side-chat runs in background");
  ok(hBusy.document.getElementById("t3-hud-prompt-ghost"), "Tab ghost visible before busy click");
  bFan.dispatch("click", { target: bFan.querySelector(".t3-comp-fan-item") });
  await flushRpc(); await sleep(20);
  eq(mb.calls.dispatch.length, 0, "busy click must not fill composer");
  eq(bFan.hidden, false, "busy click must NOT lock fan strip for current sequence");
  ok(hBusy.document.getElementById("t3-hud-prompt-ghost"), "busy click must NOT suspend Tab ghost");
  releaseAsk?.(); await flushRpc();
});

test("V72-03: claude-pixel keeps Wave2A R2 listener counts, avoids innerHTML rebuild on unchanged running state, and uses smooth alternate harmonic animations", async t => {
  const timers = trackTimerIds();
  let h;
  try {
    h = createHarness({ rpcHandler(a, p) {
      if (a === "companion:thread:state") {
        return {
          ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
          sync: { sequence: 8, state: "running", changed: 1, blocked: 0 },
        };
      }
      return defaultRpc(a, p);
    } });
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    const docTrack = trackDocument(h.document);
    const { editorEl, shell } = h.mountComposer();
    shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
    h.instance = await mountPlugin(h);
    await flushRpc(); await sleep(30);

    await change(h, "Skin", "claude-pixel"); await sleep(30);
    const host = h.document.getElementById("t3-comp-mascot-host");
    const btn = host.querySelector(".t3-comp-mascot-btn");
    ok(host.classList.contains("t3-comp-skin-claude"));
    // Wave2A R2 listener counts remain exact with fan strip mounted.
    eq(listenerCount(editorEl, "input"), 0, "editor input listener stays 0 under claude-pixel");
    eq((h.winListeners.pointermove || []).length, 0, "window pointermove listener stays 0 under claude-pixel");
    eq(docTrack.count("visibilitychange"), 1, "document visibilitychange listener stays 1 under claude-pixel");
    const beforeTimers = new Set(timers.pending.keys());
    editorEl.value = "typing"; editorEl.dispatch("input", { target: editorEl });
    const fresh2400 = [...timers.pending.entries()].filter(([id, e]) => !beforeTimers.has(id) && e.ms === 2400);
    eq(fresh2400.length, 0, "no new 2400ms timer under claude-pixel");

    // Urgent fix #1: repeated syncMascot / setState / setSkin / setLively with unchanged running HTML must NOT rewrite button.innerHTML.
    let innerWrites = 0;
    let curHtml = btn.innerHTML;
    Object.defineProperty(btn, "innerHTML", {
      configurable: true,
      get() { return curHtml; },
      set(v) { innerWrites += 1; curHtml = String(v ?? ""); },
    });
    h.fireWindow("t3-hub-sse-event", { event: "resync" });
    await sleep(650); await flushRpc();
    await change(h, "Skin", "claude-pixel"); await sleep(30);
    eq(innerWrites, 0, "unchanged claude-pixel running state must not rebuild innerHTML / reset CSS frame");

    // Urgent fix #2: all reciprocal loops use alternate + harmonic durations, zero midpoint brakes.
    const css = cssOf(h);
    includes(css,
      "t3-comp-claude-trot-3d .96s ease-in-out infinite alternate",
      "t3-comp-claude-breathe .48s ease-in-out infinite alternate",
      "t3-comp-claude-leg-a .48s ease-in-out infinite alternate",
      "t3-comp-claude-leg-b .48s ease-in-out infinite alternate",
      "t3-comp-claude-arm-l-sw .48s ease-in-out infinite alternate",
      "t3-comp-claude-arm-r-sw .48s ease-in-out infinite alternate",
      "t3-comp-scan-eyes .96s ease-in-out infinite alternate",
      "t3-comp-claude-idle-3d 4.2s ease-in-out infinite alternate",
      "t3-comp-claude-perch-idle 1.7s ease-in-out infinite alternate",
      "t3-comp-claude-tiptoe 2.1s ease-in-out infinite alternate",
      "t3-comp-claude-proud-3d 1.4s ease-in-out infinite alternate",
      "t3-comp-claude-arm-wave .7s ease-in-out infinite alternate",
      "t3-comp-claude-wait-3d 1.4s ease-in-out infinite alternate",
      "t3-comp-claude-warn-3d .56s ease-in-out infinite alternate",
      "t3-comp-claude-dance-3d .72s ease-in-out infinite alternate",
      "t3-comp-claude-dance-sh .72s ease-in-out infinite alternate"
    );
    for (const kf of ["trot-3d", "proud-3d", "warn-3d", "idle-3d", "wait-3d", "dance-3d"]) {
      const body = css.match(new RegExp(`@keyframes t3-comp-claude-${kf}\\{([^}]*(?:\\{[^}]*\\}[^}]*)*)\\}`))?.[1] ?? "";
      ok(body.length > 0, `keyframe ${kf} exists`);
      excludes(body, "25%", "75%");
    }

    h.instance.dispose();
    eq(docTrack.count("visibilitychange"), 0, "all visibilitychange detached on dispose");
  } finally {
    try { h?.instance?.dispose(); } catch {}
    timers.restore();
  }
});

// ---- V73: Right sidebar obstacle avoidance, 50% Muse 3D parity, and boss 4-card + full memory view ----
test("V73-01: panel always docks right over 会话详情 while fan strip shrinks to avoid it, restores when hidden, and prevents topbar clip", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 21, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: 21, text: "默认 Tab",
          directions: [
            { tag: "推进", tone: "green", label: "继续开发并验证", prompt: "继续开发" },
            { tag: "优化", tone: "amber", label: "优化页面布局细节", prompt: "优化布局" },
            { tag: "探讨", tone: "blue", label: "梳理后续计划", prompt: "梳理计划" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081;
  h.window.innerHeight = 1024;
  h.document.defaultView = h.window;
  const aside = h.document.createElement("aside");
  aside.setAttribute("aria-label", "会话详情");
  aside.setAttribute("role", "region");
  aside._rect = { width: 280, height: 1024, top: 0, right: 2069, bottom: 1024, left: 1789, x: 1789, y: 0 };
  h.document.body.appendChild(aside);
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  eq(host.dataset.bubblePlacement, "right", "panel stays right-docked over 会话详情 when full window right space >= 400");
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "516px", "right dock width uses full viewport (2081 - 1541 - 24 = 516)");
  eq(host.style.getPropertyValue("--t3-comp-right-offset"), "", "retired --t3-comp-right-offset is not set");
  eq(fanHost.hidden, false, "fan strip stays visible with 224px clearance (>=164px)");
  eq(host.style.getPropertyValue("--t3-comp-fan-max-w"), "192px", "fan strip shrinks to avoid 会话详情 (1777 - 1541 - 44 = 192)");
  const fanMaxW = Number.parseFloat(host.style.getPropertyValue("--t3-comp-fan-max-w"));
  const hostLeft = Number.parseFloat(host.style.left);
  ok(fanMaxW >= 120 && hostLeft + 40 + 10 + 28 + fanMaxW < 1789, `fan right edge must stay left of 1789 (maxW=${fanMaxW}, hostLeft=${hostLeft})`);

  openBubble(h); await sleep(20);
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root.classList.contains("is-right-dock") && !root.classList.contains("is-above-mascot"), "bubble stays is-right-dock over 会话详情");
  bubble(h).dispatch("click", { target: root.querySelector('[data-bubble-action="close"]') }); await sleep(20);

  // Hiding 会话详情 restores fan strip max-w to 276px while panel remains right-dock.
  aside.hidden = true;
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.style.getPropertyValue("--t3-comp-fan-max-w"), "276px", "hidden sidebar restores 276px fan width");
  eq(host.dataset.bubblePlacement, "right", "hidden sidebar keeps right dock");
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "516px", "hidden sidebar keeps 516px right dock width");
  openBubble(h); await sleep(20);
  ok(bubble(h).querySelector(".t3-comp-bubble").classList.contains("is-right-dock"), "reopened bubble docks right");

  // CSS guards for fixed right:12px anchoring, z-index:30 overlay, and unclipped topbar ⚙/×.
  const css = cssOf(h);
  includes(css,
    "right:12px",
    "max-width:calc(100vw - 24px)",
    "z-index:30",
    ".t3-comp-nav{display:flex;align-items:center;gap:3px;flex:1 1 auto;min-width:0;overflow-x:auto;scrollbar-width:none}",
    ".t3-comp-bubble.is-form-single .t3-comp-topbar,.t3-comp-bubble.is-right-dock.is-stacked .t3-comp-topbar{padding:0 10px;gap:6px;height:46px}",
    ".t3-comp-bubble.is-form-single .t3-comp-icon-btn,.t3-comp-bubble.is-right-dock.is-stacked .t3-comp-icon-btn{width:26px;height:26px}"
  );
  excludes(css, "--t3-comp-right-offset");
  // Computed opacity:0 / display:none sidebar must also be ignored.
  aside.hidden = false;
  h.window.getComputedStyle = el => el === aside ? { display: "block", visibility: "visible", opacity: "0" } : { display: "block", visibility: "visible", opacity: "1" };
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.style.getPropertyValue("--t3-comp-fan-max-w"), "276px", "opacity:0 sidebar ignored");
  eq(host.dataset.bubblePlacement, "right", "opacity:0 sidebar keeps right dock");
});

test("V73-02: Muse 3D scales to exact 50% (40x37) with fan strip, 3D aim CSS, and poke reaction on fill", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 22, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: 22, text: "默认 Tab",
          directions: [
            { tag: "推进", tone: "green", label: "继续写功能", prompt: "Muse 方向一" },
            { tag: "优化", tone: "amber", label: "打磨动效", prompt: "Muse 方向二" },
            { tag: "探讨", tone: "blue", label: "确认边界", prompt: "Muse 方向三" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  const m = h.mountComposer();
  m.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  ok(host.classList.contains("t3-comp-skin-muse-3d"), "default skin is muse-3d");
  eq(host.style.left, "1148px", "muse hostLeft = rect.right - 52");
  eq(host.style.top, "788px", "muse hostTop = rect.top - 32");
  const css = cssOf(h);
  includes(css,
    ".t3-comp-skin-muse-3d{width:40px;height:37px}",
    ".t3-comp-skin-muse-3d .t3-comp-mascot-btn{width:40px;height:37px;overflow:visible}",
    "transform:scale(.5);transform-origin:50% 100%",
    ".t3-comp-skin-muse-3d .t3-comp-avatar{width:30px;height:34px}",
    ".t3-comp-skin-muse-3d .t3-comp-fan-host{bottom:6px}",
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="0"]',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="1"]',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="2"]',
    ".t3-comp-motion-off.t3-comp-skin-muse-3d[data-fan-aim]"
  );
  const reduced = css.match(/@media \(prefers-reduced-motion:reduce\)\{[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reduced, "#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim]");
  const anchorSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/mascot-anchor.ts"), "utf8");
  includes(anchorSrc, "rect.right - 52", "rect.top - 32");

  const fanHost = host.querySelector(".t3-comp-fan-host");
  const items = fanHost.querySelectorAll(".t3-comp-fan-item");
  eq(fanHost.hidden, false, "Muse fan strip visible");
  for (const idx of [0, 1, 2]) {
    fanHost.dispatch("pointerover", { target: items[idx] });
    eq(host.getAttribute("data-fan-aim"), String(idx), `Muse hover sets data-fan-aim=${idx}`);
  }
  const hybrid = host.querySelector(".t3-comp-hybrid"); ok(hybrid);
  fanHost.dispatch("click", { target: items[1] }); await sleep(20);
  eq(m.calls.dispatch.length, 1, "Muse fan click fills once");
  eq(m.calls.dispatch[0].text, "Muse 方向二");
  eq(hybrid.dataset.hybridState, "poke", "Muse bounces with poke after fan fill");
});

test("V73-03: memory tab shows 4 boss core cards, drops fake placeholders, and renders all independent memory cards directly", async t => {
  const reqDoc = [
    "## 项目规格",
    "### 核心目标",
    "- 让老板随时掌握全仓真实进展",
    "### 做什么与有什么用",
    "- 自动提炼架构、边界和验收单，避免反复问 AI",
    "### 替代什么与提效什么",
    "- 替代手工翻文档，沟通效率提升 3 倍",
    "### 怎么深度开发",
    "- 接入自动梳理增量编译与回归基线",
    "- [已实现] 顶栏记忆入口",
  ].join("\n");
  const strategyItems = [
    { id: "m1", kind: "redline", text: "独立记忆一：禁止重启主应用", source: "manual" },
    { id: "m2", kind: "goal", text: "独立记忆二：只交付桌面端体验", source: "manual" },
    { id: "m3", kind: "preference", text: "独立记忆三：汇报先讲结论", source: "manual" },
    { id: "m4", kind: "spec", text: "独立记忆四：单文件不超过 500 行", source: "manual" },
  ];
  const { h } = await phase2Mount(t, a => {
    if (a === "companion:strategy:get") return { ok: true, revision: 5, mode: "stable", items: strategyItems, preferences: {}, ephemeral: false };
    if (a === "companion:wiki:get") return phase3Wiki({
      docs: [
        { slug: "index", title: "index", bodyMd: "内部目录", revision: 2, updatedAtMs: 200 },
        { slug: "requirements", title: "requirements", bodyMd: reqDoc, revision: 2, updatedAtMs: 200 },
        { slug: "overview", title: "overview", bodyMd: "## 概览\n核心概览说明", revision: 2, updatedAtMs: 200 },
        { slug: "boundaries", title: "boundaries", bodyMd: "## 边界\n禁止外发", revision: 2, updatedAtMs: 200 },
        { slug: "progress", title: "progress", bodyMd: "## 进度\n已上线", revision: 2, updatedAtMs: 200 },
        { slug: "log", title: "log", bodyMd: "## 日志\n完成了全仓梳理", revision: 2, updatedAtMs: 200 },
      ],
    });
    return null;
  });
  openBubble(h); await flushRpc();
  navPage(h, "memory"); await flushRpc();
  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  ok(slot, "memory page slot present");
  includes(slot.innerHTML,
    "快速接手与交接包",
    "让老板随时掌握全仓真实进展",
    "↻ 整理项目记忆", "🔒 小人私有记忆"
  );
  // Private memory book is folded by default in V11; toggle expands and collapses it cleanly.
  excludes(slot.innerHTML, "t3-comp-memory-book");
  const toggleBtn = slot.querySelector('[data-bubble-action="studio-raw-memory-toggle"]');
  ok(toggleBtn, "raw memory toggle present");
  bubble(h).dispatch("click", { target: toggleBtn }); await sleep(20);
  includes(slot.innerHTML, "t3-comp-memory-book",
    "独立记忆一：禁止重启主应用", "独立记忆二：只交付桌面端体验", "独立记忆三：汇报先讲结论", "独立记忆四：单文件不超过 500 行"
  );
  excludes(slot.innerHTML, "把 6 行菜单条", "沟通偏好 · 已锁死");
  bubble(h).dispatch("click", { target: slot.querySelector('[data-bubble-action="studio-raw-memory-toggle"]') }); await sleep(20);
  excludes(slot.innerHTML, "t3-comp-memory-book");
});

test("V73-04: overflow:clip, z-index:30, locked topbar-slot, clipped split-body/tray, explicit above-mascot height, and 3 long drafts keep all nav tabs intact", async t => {
  const longLine = "请先核对全部边界条件、确认单文件行数未超上限、补齐先红后绿契约单测，再汇报实测哈希与结论。";
  const threeDraftTurns = [
    { id: 1, role: "user", text: "第一问", createdAtMs: 1700000000000 },
    { id: 2, role: "assistant", text: "建议一正文", draftPrompt: `【大白话目标（可直接改）】${longLine}（草稿 1）\n【给执行 AI 的技术明细】明细 1`, createdAtMs: 1700000060000 },
    { id: 3, role: "user", text: "第二问", createdAtMs: 1700000120000 },
    { id: 4, role: "assistant", text: "建议二正文", draftPrompt: `【大白话目标（可直接改）】${longLine}（草稿 2）\n【给执行 AI 的技术明细】明细 2`, createdAtMs: 1700000180000 },
    { id: 5, role: "user", text: "第三问", createdAtMs: 1700000240000 },
    { id: 6, role: "assistant", text: "建议三正文", draftPrompt: `【大白话目标（可直接改）】${longLine}（草稿 3）\n【给执行 AI 的技术明细】明细 3`, createdAtMs: 1700000300000 },
  ];
  const h = createHarness({ rpcHandler: w5bHistoryRpc(threeDraftTurns) });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1100;
  h.window.innerHeight = 900;
  h.document.defaultView = h.window;
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());

  const m = h.mountComposer();
  m.shell._rect = { width: 600, height: 80, top: 500, right: 900, bottom: 580, left: 300, x: 300, y: 500 };
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  openBubble(h); await flushRpc(); await sleep(40);
  const host = h.document.getElementById("t3-comp-mascot-host");
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(host && root, "host and bubble root mounted");
  eq(host.dataset.bubblePlacement, "above", "true narrow viewport (1100 - 900 - 24 < 400) uses above placement");
  ok(root.classList.contains("is-above-mascot"), "bubble applies is-above-mascot");

  const tray = root.querySelector(".t3-comp-pane-tray");
  ok(tray, "tray pane present");
  eq((tray.innerHTML.match(/class="t3-comp-draft-strip"/g) || []).length, 3, "all 3 long draft cards rendered in tray");

  const topSlot = root.querySelector(".t3-comp-topbar-slot");
  ok(topSlot, "topbar-slot present with 3 long drafts in above mode");
  const topHtml = topSlot.innerHTML;
  includes(topHtml, 'class="t3-comp-topbar"', "侧聊", "架构动线", "接手与规矩", "监工循环", "⚙", "×");
  for (const page of ["chat", "arch", "memory", "loop", "settings"]) {
    includes(topHtml, `data-bubble-action="nav-page" data-page="${page}"`);
  }
  includes(topHtml, 'data-bubble-action="close"');

  const css = cssOf(h);
  const ruleBody = sel => {
    const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return css.match(new RegExp(`${escaped}\\{([^}]*)\\}`))?.[1] ?? "";
  };
  includes(ruleBody(".t3-comp-bubble.is-floating.is-wide"), "overflow:hidden", "overflow:clip");
  includes(ruleBody(".t3-comp-bubble.is-sidechat.is-wide"), "overflow:hidden", "overflow:clip");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-right-dock"), "right:12px", "max-width:calc(100vw - 24px)", "z-index:30", "overflow:hidden", "overflow:clip");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-above-mascot"), "right:12px", "max-width:calc(100vw - 24px)", "z-index:30", "overflow:hidden", "overflow:clip", "height:min(620px,");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-right-dock.is-form-dual"), "top:52px", "bottom:14px", "right:12px", "max-width:calc(100vw - 24px)", "z-index:30");
  includes(ruleBody(".t3-comp-bubble.is-form-suggest"), "width:min(560px,calc(100vw - 24px))", "max-height:min(620px,calc(100vh - 96px))");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-right-dock.is-form-suggest"), "left:var(--t3-comp-suggest-left,auto)", "right:auto", "width:min(580px,var(--t3-comp-right-w,560px))", "max-height:min(620px,calc(100vh - 96px))", "max-width:calc(100vw - 24px)", "z-index:30", "height:auto");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-above-mascot.is-form-suggest"), "right:12px", "width:min(560px,calc(100vw - 24px))", "max-height:min(580px,var(--t3-comp-above-max-h,calc(100vh - 180px)))", "max-width:calc(100vw - 24px)", "z-index:30", "height:auto");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-right-dock.is-form-single"), "top:auto", "bottom:14px", "width:min(480px,var(--t3-comp-right-w,480px))", "height:min(560px,calc((100vh - 66px) * 0.6))", "max-height:min(560px,calc((100vh - 66px) * 0.6))", "min-height:min(320px,calc(100vh - 120px))");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-above-mascot.is-form-single"), "width:min(480px,calc(100vw - 24px))", "height:min(372px,calc(var(--t3-comp-above-max-h,calc(100vh - 240px)) * 0.6))", "max-height:min(372px,calc(var(--t3-comp-above-max-h,calc(100vh - 240px)) * 0.6))", "min-height:min(260px,var(--t3-comp-above-max-h,calc(100vh - 240px)))");
  includes(ruleBody(".t3-comp-topbar-slot"), "flex:0 0 auto", "position:relative", "z-index:3", "background:var(--t3-comp-bg)");
  includes(ruleBody(".t3-comp-split-body"), "overflow:hidden", "min-height:0", "flex:1 1 0");
  includes(ruleBody(".t3-comp-bubble.is-form-single .t3-comp-split-body"), "overflow:hidden", "min-height:0");
  includes(ruleBody(".t3-comp-bubble.is-right-dock.is-stacked .t3-comp-split-body"), "overflow:hidden", "min-height:0");
  includes(ruleBody(".t3-comp-bubble.is-form-suggest .t3-comp-split-body"), "overflow:hidden", "min-height:0");
  includes(ruleBody(".t3-comp-bubble.is-form-single:not(.is-board-open) .t3-comp-pane-tray"), "overflow:hidden", "max-height:min(42%,260px)");
  includes(ruleBody(".t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open) .t3-comp-pane-tray"), "overflow:hidden", "max-height:min(42%,260px)");
  includes(ruleBody(".t3-comp-bubble.is-form-suggest .t3-comp-pane-tray"), "overflow:hidden", "max-height:min(430px,calc(100vh - 210px))");
  includes(ruleBody(".t3-comp-bubble.is-form-suggest .t3-comp-pane-chat"), "flex:0 1 auto", "min-height:0", "overflow:hidden");
  includes(ruleBody(".t3-comp-armory-slot[hidden]"), "display:none!important");
  includes(ruleBody(".t3-comp-bubble.is-form-suggest .t3-comp-armory-slot"), "height:auto", "flex:0 1 auto", "min-height:0", "margin:6px 10px 0", "display:flex", "flex-direction:column");
  includes(ruleBody(".t3-comp-bubble.is-form-suggest .t3-comp-armory-menu"), "position:static", "left:auto", "right:auto", "bottom:auto", "flex:0 1 auto", "min-height:0", "max-height:min(200px,calc(100vh - 260px))", "box-shadow:none");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-above-mascot:not(.is-form-suggest) .t3-comp-armory-menu"), "max-height:max(120px,min(320px,calc(var(--t3-comp-above-max-h,calc(100vh - 240px)) - 144px)))");
  includes(ruleBody(".t3-comp-bubble.is-wide.is-right-dock:not(.is-form-suggest) .t3-comp-armory-menu"), "max-height:max(120px,min(320px,calc(100vh - 220px)))");

  // In suggest mode, opening "/" reveals /scout and /grill in-flow and closing restores hidden.
  const suggestBtn = topSlot.querySelectorAll('[data-bubble-action="layout-form"]').find(el => el.getAttribute("data-form") === "suggest");
  ok(suggestBtn, "suggest layout button present");
  bubble(h).dispatch("click", { target: suggestBtn }); await sleep(20);
  ok(root.classList.contains("is-form-suggest"), "switched to suggest mode");
  const armorySlot = root.querySelector(".t3-comp-armory-slot");
  ok(armorySlot, "armory slot present");
  eq(armorySlot.hidden, true, "armory slot starts hidden in suggest mode");
  bubbleAction(h, "open-armory"); await sleep(20);
  eq(armorySlot.hidden, false, "open-armory shows armory slot in suggest mode");
  includes(armorySlot.innerHTML, "/scout", "/grill");
  bubbleAction(h, "open-armory"); await sleep(20);
  eq(armorySlot.hidden, true, "second open-armory hides armory slot in suggest mode");
});

// ---- V74: 2.5D full-body Muse mascot (02 standing look-around core, zero glasses) ----
test("V74-01: 4 full-body WebP assets, 4-layer orthogonal m25 stage, zero glasses/fx-spark, and legacy contract parity", async t => {
  const assetDir = path.join(REPO, "plugins/t3-hub-companion/assets/hybrid");
  for (const name of [
    "bodyBlank.webp", "bodyChecking.webp", "bodyHappy.webp", "bodyWarn.webp",
    "fullComplete.webp", "pawL.webp", "pawR.webp",
    "fullStand.webp", "fullCheer.webp", "fullNap.webp", "fullBack.webp",
  ]) {
    ok(fs.existsSync(path.join(assetDir, name)), `hybrid asset exists: ${name}`);
  }
  const hybridSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/muse-hybrid.ts"), "utf8");
  const stylesSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/styles.ts"), "utf8");
  eq((hybridSrc.match(/\.innerHTML =/g) || []).length, 1, "muse-hybrid keeps strictly one innerHTML assignment");
  includes(hybridSrc,
    "fullStand", "fullCheer", "fullNap", "fullBack",
    "fullStand.webp", "fullCheer.webp", "fullNap.webp", "fullBack.webp",
    "HYBRID_ASSETS", "passive: true", "translate3d(", "45000", "3200", "2400",
    "t3-comp-hybrid is-m25", "t3-comp-m25-stage", "t3-comp-fx-star",
    "t3-comp-fx-zzz", "t3-comp-fx-heart"
  );
  excludes(hybridSrc, "fx-spark", "spark-pop", "t3-comp-fx-think", "t3-comp-td1", "t3-comp-td2", "t3-comp-td3", "preserve-3d");
  excludes(stylesSrc, "fx-spark", "spark-pop", "t3-comp-fx-think", "t3-comp-td1", "t3-comp-td2", "t3-comp-td3");
  ok(hybridSrc.split("\n").length <= 500, "muse-hybrid.ts <= 500 lines");
  ok(stylesSrc.split("\n").length <= 500, "styles.ts <= 500 lines");

  const h = createHarness();
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.mountComposer();
  for (const fn of h.eventHandlers.visible || []) fn({});
  await sleep(30);
  const host = h.document.getElementById("t3-comp-mascot-host"); ok(host);
  const hybrid = host.querySelector(".t3-comp-hybrid"); ok(hybrid);
  ok(hybrid.classList.contains("is-m25"), "muse-hybrid root carries is-m25");
  eq(hybrid.dataset.hybridState, "idle");

  const html = host.innerHTML;
  includes(html,
    "t3-comp-m25-stage", "t3-comp-m25-track", "t3-comp-m25-ground", "t3-comp-m25-persp",
    "t3-comp-m25-actor", "t3-comp-m25-svg",
    'id="t3m25-stand"', 'id="t3m-al"', 'id="t3m-ar"', 'id="t3m-ll"', 'id="t3m-lr"', 'id="t3m-torso"',
    "t3-comp-m25-pose-stand", "t3-comp-m25-pose-peek", "t3-comp-m25-pose-cheer",
    "t3-comp-m25-pose-nap", "t3-comp-m25-pose-back",
    "t3-comp-fx-star", "t3-comp-s1", "t3-comp-s2",
    "t3-comp-perch-shadow", "t3-comp-upper-stage", "t3-comp-body-mover",
    "t3-comp-hybrid-face-svg", "t3-comp-fg-paw", "t3-comp-paw-l", "t3-comp-paw-r",
    "t3-comp-full-complete", "t3-comp-fx-zzz", "t3-comp-fx-heart",
    "t3-comp-gaze-pupils", "t3-comp-blink-lid", "t3-comp-mascot-badge"
  );
  // Single embedded stand definition and flat SVG (no preserve-3d on svg).
  eq((html.match(/id="t3m25-stand"/g) || []).length, 1, "single #t3m25-stand def");
  excludes(html.match(/<svg class="t3-comp-m25-svg"[^>]*>/)?.[0] ?? "", "preserve-3d");
  // Ground shadow lives outside .t3-comp-m25-persp so 3D tilt never clips feet.
  ok(html.indexOf("t3-comp-m25-ground") > html.indexOf("t3-comp-m25-track"), "ground inside track");
  ok(html.indexOf("t3-comp-m25-ground") < html.indexOf("t3-comp-m25-persp"), "ground before persp wrapper");

  const css = cssOf(h);
  includes(css,
    ".t3-comp-hybrid.is-m25 .t3-comp-upper-stage,.t3-comp-hybrid.is-m25 .t3-comp-fg-paw,.t3-comp-hybrid.is-m25 .t3-comp-full-complete,.t3-comp-hybrid.is-m25 .t3-comp-perch-shadow{opacity:0;visibility:hidden}",
    ".t3-comp-m25-stage{position:absolute;left:-12px;bottom:6px;width:104px;height:104px;pointer-events:none;z-index:5;overflow:visible}",
    "perspective:380px",
    ".t3-comp-m25-al{transform-origin:27px 45px}",
    ".t3-comp-m25-ar{transform-origin:73px 45px}",
    ".t3-comp-m25-ll{transform-origin:38px 79px}",
    ".t3-comp-m25-lr{transform-origin:62px 79px}",
    ".t3-comp-skin-muse-3d{width:40px;height:37px}",
    ".t3-comp-skin-muse-3d .t3-comp-mascot-btn{width:40px;height:37px;overflow:visible}",
    "transform:scale(.5);transform-origin:50% 100%",
    '.t3-comp-hybrid[data-hybrid-state="waiting"] .t3-comp-body-mover{transform:translateY(3px) rotate(-8deg)}'
  );
  // Each of the 4 new 256x256 WebP assets is inlined as a base64 data URL in compiled ui.js.
  for (const name of ["fullStand.webp", "fullCheer.webp", "fullNap.webp", "fullBack.webp"]) {
    const b64Prefix = fs.readFileSync(path.join(assetDir, name)).toString("base64").slice(0, 48);
    includes(uiSource, `data:image/webp;base64,${b64Prefix}`);
  }
});

test("V74-02: m25 state animations, fan-aim, peekaboo butt-wiggle+cheer, and motion-off/reduced-motion guards", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 31, state: "idle", changed: 0, blocked: 0 },
        tabSuggestion: {
          sequence: 31, text: "默认",
          directions: [
            { tag: "推进", tone: "green", label: "继续", prompt: "P0" },
            { tag: "优化", tone: "amber", label: "打磨", prompt: "P1" },
            { tag: "探讨", tone: "blue", label: "确认", prompt: "P2" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  const m = h.mountComposer();
  m.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const css = cssOf(h);
  includes(css,
    "@keyframes t3-comp-h-m25-peek-idle{", "t3-comp-h-m25-peek-idle 4.2s ease-in-out infinite alternate",
    "@keyframes t3-comp-h-m25-typing{", "rotateY(-13deg) rotateX(5deg)",
    "@keyframes t3-comp-h-m25-patrol{", "translate3d(-5px,0,0)", "t3-comp-h-m25-patrol 10.4s ease-in-out infinite",
    "@keyframes t3-comp-h-m25-turn{", "@keyframes t3-comp-h-m25-chk-sl{", "@keyframes t3-comp-h-m25-chk-st{", "@keyframes t3-comp-h-m25-chk-sr{", "@keyframes t3-comp-h-m25-bob{",
    "@keyframes t3-comp-h-m25-leg-a{", "@keyframes t3-comp-h-m25-leg-b{",
    "@keyframes t3-comp-h-m25-run-al{", "@keyframes t3-comp-h-m25-run-ar{",
    "@keyframes t3-comp-h-m25-cheer{", "translate3d(0,-22px,0)", "@keyframes t3-comp-h-star-rise{",
    '.t3-comp-hybrid.is-m25[data-hybrid-state="complete"] .t3-comp-m25-pose-cheer',
    '.t3-comp-hybrid[data-hybrid-state="complete"] .t3-comp-fx-star{opacity:1}',
    "@keyframes t3-comp-h-m25-hop{", "translate3d(0,-18px,0)",
    '.t3-comp-lively .t3-comp-hybrid.is-m25[data-hybrid-state="warn"] .t3-comp-m25-actor{animation:t3-comp-h-m25-hop 1.05s',
    '.t3-comp-lively .t3-comp-hybrid.is-m25[data-hybrid-state="waiting"] .t3-comp-m25-actor{animation:t3-comp-h-m25-hop 1.6s',
    "@keyframes t3-comp-h-m25-nap{", "scale3d(.985,1.045,1)",
    '.t3-comp-hybrid.is-m25[data-hybrid-state="sleep"] .t3-comp-m25-pose-nap',
    "@keyframes t3-comp-h-m25-poke{",
    "@keyframes t3-comp-h-m25-peek{", "rotateY(18deg)", "rotateY(-14deg)", "rotateZ(-10deg)", "rotateZ(10deg)",
    "@keyframes t3-comp-h-m25-pk-peek{", "@keyframes t3-comp-h-m25-pk-stand{", "@keyframes t3-comp-h-m25-pk-sr{", "@keyframes t3-comp-h-m25-pk-back{", "@keyframes t3-comp-h-m25-pk-sl{", "@keyframes t3-comp-h-m25-pk-cheer{",
    "t3-comp-h-heart-rise 1s ease-out 1.8s both",
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim] .t3-comp-m25-track{animation-play-state:paused}',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="0"] .t3-comp-m25-actor',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="0"] .t3-comp-m25-ar{transform:rotate(-42deg)}',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="1"] .t3-comp-m25-actor',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="1"] .t3-comp-m25-ar{transform:rotate(-26deg)}',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="2"] .t3-comp-m25-actor',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="2"] .t3-comp-m25-ar{transform:rotate(-10deg)}',
    ".t3-comp-motion-off .t3-comp-m25-stage",
    ".t3-comp-motion-off .t3-comp-fx-star",
    ".t3-comp-motion-off.t3-comp-skin-muse-3d[data-fan-aim] .t3-comp-m25-actor",
    ".t3-comp-motion-off.t3-comp-skin-muse-3d[data-fan-aim] .t3-comp-m25-ar",
    ".t3-comp-motion-off.t3-comp-skin-muse-3d[data-fan-aim] .t3-comp-m25-track"
  );
  const reducedHybrid = css.match(/@media \(prefers-reduced-motion: reduce\)\{\.t3-comp-m25-stage[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reducedHybrid, ".t3-comp-m25-actor", ".t3-comp-fx-star", "animation:none!important;transition:none!important");
  const reducedMain = css.match(/@media \(prefers-reduced-motion:reduce\)\{[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reducedMain, "#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim] .t3-comp-m25-actor", ".t3-comp-fx-star");

  // Runtime state mapping + badge check + fan aim hover + 3-click peekaboo egg.
  const host = h.document.getElementById("t3-comp-mascot-host");
  const hybrid = host.querySelector(".t3-comp-hybrid");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  const items = fanHost.querySelectorAll(".t3-comp-fan-item");
  for (const idx of [0, 1, 2]) {
    fanHost.dispatch("pointerover", { target: items[idx] });
    eq(host.getAttribute("data-fan-aim"), String(idx), `m25 fan-aim=${idx}`);
  }
  fanHost.dispatch("pointerleave", { target: fanHost });
  eq(host.getAttribute("data-fan-aim"), null, "m25 fan-aim cleared on leave");

  const btn = host.querySelector(".t3-comp-mascot-btn");
  btn.dispatch("click", { target: btn }); await sleep(10);
  eq(hybrid.dataset.hybridState, "poke");
  btn.dispatch("click", { target: btn }); btn.dispatch("click", { target: btn }); await sleep(10);
  eq(hybrid.dataset.hybridState, "peekaboo");
  await change(h, "Skin", "claude-pixel"); await sleep(30);
  eq(hybrid.dataset.hybridState, "idle", "switching away clears peekaboo cleanly");
});

// ---- V75: Full-volume 4-way side turns (zero card-flip) + default peek + 6 idle mini-skits ----
test("V75-01: fullSide.webp inlined, 7 pose layers, default peek, zero card-flip rotateY (>24deg), and motion guards", async t => {
  const assetDir = path.join(REPO, "plugins/t3-hub-companion/assets/hybrid");
  ok(fs.existsSync(path.join(assetDir, "fullSide.webp")), "fullSide.webp exists");
  const sideB64Prefix = fs.readFileSync(path.join(assetDir, "fullSide.webp")).toString("base64").slice(0, 48);
  includes(uiSource, `data:image/webp;base64,${sideB64Prefix}`);

  const hybridSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/muse-hybrid.ts"), "utf8");
  const stylesSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/styles.ts"), "utf8");
  eq(fs.readdirSync(path.join(REPO, "hud-ui/src/companion")).filter(f => f.endsWith(".ts")).length, 31, "companion/*.ts stays 31");
  eq((hybridSrc.match(/\.innerHTML =/g) || []).length, 1, "strictly one innerHTML assignment");
  ok(hybridSrc.split("\n").length <= 500, "muse-hybrid.ts <= 500 lines");
  ok(stylesSrc.split("\n").length <= 500, "styles.ts <= 500 lines");
  includes(hybridSrc, "fullSide", "fullSide.webp", "t3m25-side", "pose-side-r", "pose-side-l", "pk-body", "pk-pl", "pk-pr", "translate(100 0) scale(-1 1)");
  excludes(hybridSrc, "fx-spark", "spark-pop", "t3-comp-fx-think", "t3-comp-td1", "t3-comp-td2", "t3-comp-td3", "preserve-3d");
  excludes(stylesSrc, "fx-spark", "spark-pop", "t3-comp-fx-think", "t3-comp-td1", "t3-comp-td2", "t3-comp-td3");

  const h = createHarness();
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.mountComposer();
  for (const fn of h.eventHandlers.visible || []) fn({});
  await sleep(30);
  const host = h.document.getElementById("t3-comp-mascot-host");
  const html = host.innerHTML;
  for (const cls of [
    "t3-comp-m25-pose-peek", "t3-comp-m25-pose-stand", "t3-comp-m25-pose-side-r",
    "t3-comp-m25-pose-side-l", "t3-comp-m25-pose-back", "t3-comp-m25-pose-cheer", "t3-comp-m25-pose-nap",
    "t3-comp-m25-pk-body", "t3-comp-m25-pk-pl", "t3-comp-m25-pk-pr",
  ]) includes(html, cls);
  eq((html.match(/id="t3m25-side"/g) || []).length, 1, "single #t3m25-side def reused by both sides");
  includes(html, 'transform="translate(100 0) scale(-1 1)"><use href="#t3m25-side"/>', 'preserveAspectRatio="xMidYMax meet"');

  const css = cssOf(h);
  // Anti-card-flip guard: forbid 90/180/270/450/630/720deg and verify EVERY rotateY in m25 rules has |deg| <= 24.
  for (const bad of ["rotateY(90deg)", "rotateY(180deg)", "rotateY(270deg)", "rotateY(450deg)", "rotateY(630deg)", "rotateY(720deg)"]) {
    excludes(stylesSrc, bad);
    excludes(css, bad);
  }
  const m25Blocks = stylesSrc.match(/const MASCOT_HYBRID_RULES[\s\S]*?\];/)?.[0] ?? "";
  const rotMatches = [...m25Blocks.matchAll(/rotateY\((-?\d+(?:\.\d+)?)deg\)/g)];
  ok(rotMatches.length >= 10, "m25 keyframes contain bounded rotateY tilt angles");
  for (const m of rotMatches) {
    ok(Math.abs(Number(m[1])) <= 24, `m25 rotateY(${m[1]}deg) must stay <= 24deg`);
  }
  // Default peek pose, paw wave origin, side-facing patrol, fan-aim peek paw, and reduced-motion freezes.
  includes(css,
    ".t3-comp-m25-pose-peek{opacity:1}",
    ".t3-comp-m25-pk-pr{transform-origin:65px 89px}",
    '.t3-comp-hybrid.is-m25[data-hybrid-state="checking"] .t3-comp-m25-pose-peek',
    '.t3-comp-lively .t3-comp-hybrid.is-m25[data-hybrid-state="checking"] .t3-comp-m25-pose-side-l',
    '.t3-comp-lively .t3-comp-hybrid.is-m25[data-hybrid-state="checking"] .t3-comp-m25-pose-side-r',
    '.t3-comp-lively .t3-comp-hybrid.is-m25[data-hybrid-state="typing"] .t3-comp-m25-pk-pl',
    '.t3-comp-lively .t3-comp-hybrid.is-m25[data-hybrid-state="typing"] .t3-comp-m25-pk-pr',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="0"] .t3-comp-m25-pk-pr',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="1"] .t3-comp-m25-pk-pr',
    '#t3-comp-mascot-host.t3-comp-skin-muse-3d[data-fan-aim="2"] .t3-comp-m25-pk-pr',
    ".t3-comp-motion-off .t3-comp-m25-pk-pr",
    ".t3-comp-motion-off.t3-comp-skin-muse-3d[data-fan-aim] .t3-comp-m25-pk-pr"
  );
  excludes(css, ".t3-comp-m25-pose-stand{opacity:1}");
  const reducedHybrid = css.match(/@media \(prefers-reduced-motion: reduce\)\{\.t3-comp-m25-stage[\s\S]*?\}\}/)?.[0] ?? "";
  includes(reducedHybrid, ".t3-comp-m25-pk-body", ".t3-comp-m25-pk-pl", ".t3-comp-m25-pk-pr", "t3-comp-m25-pk-pr{animation:none!important;transition:none!important}");
});

test("V75-02: 6 shuffled idle mini-skits, no sleep timer reset, and full timer cleanup on typing/suspend/hidden/lively-off/dispose", async t => {
  // Deterministic fake timer clock scoped strictly to the plugin VM sandbox.
  let now = 0, nextId = 1;
  const timers = new Map();
  const fakeSetTimeout = (fn, delay = 0, ...args) => {
    const id = nextId++, d = Math.max(0, Number(delay) || 0);
    const entry = { id, fn: () => fn(...args), delay: d, at: now + d, cleared: false };
    timers.set(id, entry);
    return { id, unref() { return this; }, ref() { return this; } };
  };
  const fakeClearTimeout = h => {
    const key = h && typeof h === "object" ? h.id : h;
    const entry = timers.get(key);
    if (entry) { entry.cleared = true; timers.delete(key); }
  };
  const advance = ms => {
    const target = now + ms;
    while (true) {
      let earliest = null;
      for (const e of timers.values()) {
        if (!e.cleared && e.at <= target && (!earliest || e.at < earliest.at || (e.at === earliest.at && e.id < earliest.id))) earliest = e;
      }
      if (!earliest) break;
      now = earliest.at;
      earliest.cleared = true;
      timers.delete(earliest.id);
      earliest.fn();
    }
    now = target;
  };
  const pendingIdleActTimers = () => [...timers.values()].filter(e => !e.cleared && e.delay >= 9000 && e.delay <= 13000);
  const pendingSleepTimers = () => [...timers.values()].filter(e => !e.cleared && e.delay === 45000);

  const h = makeHarness(dom, sandbox => {
    sandbox.setTimeout = fakeSetTimeout;
    sandbox.clearTimeout = fakeClearTimeout;
    vm.runInNewContext(uiSource, Object.assign(sandbox, { crypto: require("node:crypto").webcrypto, TextEncoder }), { filename: "ui.js" });
  });
  const docTrack = trackDocument(h.document);
  h.instance = await mountPlugin(h);
  const { editorEl } = h.mountComposer();
  for (const fn of h.eventHandlers.visible || []) fn({});
  await sleep(20);
  t.after(() => h.instance.dispose());

  const host = h.document.getElementById("t3-comp-mascot-host");
  const hybrid = host.querySelector(".t3-comp-hybrid");
  ok(hybrid);
  eq(hybrid.dataset.hybridState, "idle");
  eq(hybrid.dataset.idleAct, undefined, "no idleAct at t=0");

  // CSS rules cover all 6 idle mini-skits.
  const css = cssOf(h);
  for (const act of ["wave", "stand", "wiggle", "hop", "cheer", "spin"]) {
    includes(css, `[data-hybrid-state="idle"][data-idle-act="${act}"]`);
  }
  includes(css,
    "@keyframes t3-comp-h-m25-wave-paw{",
    "@keyframes t3-comp-h-m25-ia-stand{",
    "@keyframes t3-comp-h-m25-wig-sr{",
    "@keyframes t3-comp-h-m25-wig-back{",
    "@keyframes t3-comp-h-m25-wig-sl{",
    "@keyframes t3-comp-h-m25-ia-hop{",
    "@keyframes t3-comp-h-m25-ia-ch-ch{",
    "@keyframes t3-comp-h-m25-ia-spin{"
  );

  // Verify initial sleep deadline & skit timer range (9000..13000ms).
  const initialSleep = pendingSleepTimers();
  eq(initialSleep.length, 1, "one 45s sleep timer armed");
  const sleepDeadline = initialSleep[0].at;
  eq(pendingIdleActTimers().length, 1, "one idleAct timer armed");

  // Run 3 skits while confirming sleep deadline NEVER resets, then hit sleep at 45s!
  const seen = new Set();
  let prevAct = null;
  for (let i = 0; i < 3; i++) {
    const nextActTimer = pendingIdleActTimers()[0]; ok(nextActTimer);
    advance(nextActTimer.at - now);
    const act = hybrid.dataset.idleAct;
    ok(["wave", "stand", "wiggle", "hop", "cheer", "spin"].includes(act), `valid skit #${i}: ${act}`);
    ok(act !== prevAct, `no consecutive repeat (${prevAct} -> ${act})`);
    eq(hybrid.dataset.hybridState, "idle", "hybridState remains idle during mini-skit");
    eq(pendingSleepTimers()[0]?.at, sleepDeadline, "idle mini-skit must NOT reset 45s sleep timer");
    seen.add(act); prevAct = act;
    advance(3300);
    eq(hybrid.dataset.idleAct, undefined, "mini-skit clears data-idle-act after completion");
  }
  advance(sleepDeadline - now);
  eq(hybrid.dataset.hybridState, "sleep", "45s sleep still fires right on schedule");
  eq(hybrid.dataset.idleAct, undefined, "sleep clears data-idle-act");
  eq(pendingIdleActTimers().length, 0, "no idleAct timer runs during sleep");

  // Wake via input, let 9 more skits play across bag refills to verify all 6 distinct skits appear without repeats.
  editorEl.value = "a"; editorEl.dispatch("input", { target: editorEl });
  eq(hybrid.dataset.hybridState, "typing");
  eq(hybrid.dataset.idleAct, undefined);
  eq(pendingIdleActTimers().length, 0, "typing prevents idleAct timer");
  advance(2500);
  eq(hybrid.dataset.hybridState, "idle");
  for (let i = 0; i < 9; i++) {
    const sleepT = pendingSleepTimers()[0];
    let nextActTimer = pendingIdleActTimers()[0];
    if (!nextActTimer || (sleepT && sleepT.at <= nextActTimer.at + 3300)) {
      editorEl.value = ""; editorEl.dispatch("input", { target: editorEl });
      advance(10);
      nextActTimer = pendingIdleActTimers()[0];
    }
    ok(nextActTimer, `skit timer armed #${i}`);
    advance(nextActTimer.at - now);
    const act = hybrid.dataset.idleAct;
    ok(["wave", "stand", "wiggle", "hop", "cheer", "spin"].includes(act), `valid skit #${i + 3}: ${act}`);
    ok(act !== prevAct, `no consecutive repeat across bag refill (${prevAct} -> ${act})`);
    seen.add(act); prevAct = act;
    advance(3300);
  }
  eq(seen.size, 6, `all 6 distinct idle skits played: ${[...seen].join(",")}`);
  editorEl.value = ""; editorEl.dispatch("input", { target: editorEl }); advance(10);

  // Typing mid-skit cancels active skit & timers immediately.
  advance(pendingIdleActTimers()[0].at - now);
  ok(hybrid.dataset.idleAct, "skit active before typing");
  editorEl.value = "hi"; editorEl.dispatch("input", { target: editorEl });
  eq(hybrid.dataset.hybridState, "typing");
  eq(hybrid.dataset.idleAct, undefined, "typing clears active idleAct");
  eq(pendingIdleActTimers().length, 0, "typing clears idleAct timer");
  advance(2500);
  eq(hybrid.dataset.hybridState, "idle");

  // Skin switch (suspend) mid-skit clears active skit & timers.
  advance(pendingIdleActTimers()[0].at - now);
  ok(hybrid.dataset.idleAct, "skit active before skin switch");
  await change(h, "Skin", "claude-pixel"); await sleep(20);
  eq(hybrid.dataset.idleAct, undefined, "suspend clears active idleAct");
  eq(pendingIdleActTimers().length, 0, "suspend clears idleAct timer");
  await change(h, "Skin", "muse-3d"); await sleep(20);
  eq(pendingIdleActTimers().length, 1, "returning to muse-3d resumes idleAct scheduler");

  // document.hidden mid-skit clears active skit & timers.
  advance(pendingIdleActTimers()[0].at - now);
  ok(hybrid.dataset.idleAct, "skit active before doc.hidden");
  h.document.hidden = true;
  docTrack.fire("visibilitychange");
  advance(10);
  eq(hybrid.dataset.idleAct, undefined, "doc.hidden clears active idleAct");
  eq(pendingIdleActTimers().length, 0, "doc.hidden clears idleAct timer");
  h.document.hidden = false;
  docTrack.fire("visibilitychange");
  advance(10);
  eq(pendingIdleActTimers().length, 1, "visible again resumes idleAct scheduler");

  // livelyMotion=false mid-skit clears active skit & timers.
  advance(pendingIdleActTimers()[0].at - now);
  ok(hybrid.dataset.idleAct, "skit active before lively-off");
  await change(h, "Lively", "", false); await sleep(20);
  eq(hybrid.dataset.idleAct, undefined, "livelyMotion=false clears active idleAct");
  eq(pendingIdleActTimers().length, 0, "livelyMotion=false clears idleAct timer");
  await change(h, "Lively", "", true); await sleep(20);
  eq(pendingIdleActTimers().length, 1, "livelyMotion=true resumes idleAct scheduler");

  // dispose() mid-skit clears active skit & ALL idleAct timers.
  advance(pendingIdleActTimers()[0].at - now);
  ok(hybrid.dataset.idleAct, "skit active before dispose");
  h.instance.dispose();
  eq(hybrid.dataset.idleAct, undefined, "dispose clears active idleAct");
  eq(pendingIdleActTimers().length, 0, "dispose clears idleAct timer");
  eq(pendingSleepTimers().length, 0, "dispose clears sleep timer");
});

test("V75-03: occlusion (host.hidden=true) and prefers-reduced-motion clear transient peekaboo/typing/poke so state never deadlocks", async t => {
  const makeFakeClock = () => {
    let now = 0, nextId = 1;
    const timers = new Map();
    return {
      get now() { return now; },
      pendingIdleActTimers: () => [...timers.values()].filter(e => !e.cleared && e.delay >= 9000 && e.delay <= 13000),
      setTimeout: (fn, delay = 0, ...args) => {
        const id = nextId++, d = Math.max(0, Number(delay) || 0);
        timers.set(id, { id, fn: () => fn(...args), delay: d, at: now + d, cleared: false });
        return { id, unref() { return this; }, ref() { return this; } };
      },
      clearTimeout: h => {
        const key = h && typeof h === "object" ? h.id : h;
        const entry = timers.get(key);
        if (entry) { entry.cleared = true; timers.delete(key); }
      },
      advance: ms => {
        const target = now + ms;
        while (true) {
          let earliest = null;
          for (const e of timers.values()) {
            if (!e.cleared && e.at <= target && (!earliest || e.at < earliest.at || (e.at === earliest.at && e.id < earliest.id))) earliest = e;
          }
          if (!earliest) break;
          now = earliest.at; earliest.cleared = true; timers.delete(earliest.id); earliest.fn();
        }
        now = target;
      },
    };
  };

  // Scenario A: peekaboo -> #t3-hub-settings-panel occlusion -> close -> idle + idleAct resumes + complete works.
  {
    const clock = makeFakeClock();
    const h = makeHarness(dom, sandbox => {
      sandbox.setTimeout = clock.setTimeout;
      sandbox.clearTimeout = clock.clearTimeout;
      vm.runInNewContext(uiSource, Object.assign(sandbox, { crypto: require("node:crypto").webcrypto, TextEncoder }), { filename: "ui.js" });
    }, {
      rpcHandler(a, p) {
        if (a.endsWith(":analyze")) {
          return { ok: true, analysis: { type: "Final", verdict: "complete", text: "都做完了", refs: [], primary_action: null }, revision: 3, rounds: 1 };
        }
        return defaultRpc(a, p);
      },
    });
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    h.mountComposer();
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    const host = h.document.getElementById("t3-comp-mascot-host");
    const hybrid = host.querySelector(".t3-comp-hybrid");
    const btn = host.querySelector(".t3-comp-mascot-btn");
    btn.dispatch("click", { target: btn }); btn.dispatch("click", { target: btn }); btn.dispatch("click", { target: btn });
    eq(hybrid.dataset.hybridState, "peekaboo", "3 clicks enter peekaboo");

    const panel = h.document.createElement("div");
    panel.id = "t3-hub-settings-panel";
    panel.hidden = false;
    h.document.body.appendChild(panel);
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    eq(host.hidden, true, "settings panel occludes mascot host");
    eq(hybrid.dataset.hybridState, "idle", "occlusion clears peekaboo immediately");

    panel.hidden = true;
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    eq(host.hidden, false, "closing settings panel restores mascot host");
    eq(hybrid.dataset.hybridState, "idle", "restored mascot is idle, not stuck in peekaboo");
    eq(clock.pendingIdleActTimers().length, 1, "idle mini-skit scheduler resumes after occlusion");
    clock.advance(clock.pendingIdleActTimers()[0].at - clock.now);
    ok(hybrid.dataset.idleAct, "idle mini-skit fires after un-occlusion");

    if (!bubble(h)) btn.dispatch("click", { target: btn });
    await sleep(10);
    click(h, "analyze"); await flushRpc(); await sleep(20);
    eq(hybrid.dataset.hybridState, "complete", "setBaseState('complete') transitions cleanly after un-occlusion");
    eq(hybrid.dataset.idleAct, undefined, "complete clears active idle mini-skit");
  }

  // Scenario B: typing -> [role="dialog"] occlusion -> close (no further input) -> idle (not stuck in typing).
  {
    const h = createHarness();
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    const { editorEl } = h.mountComposer();
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    const host = h.document.getElementById("t3-comp-mascot-host");
    const hybrid = host.querySelector(".t3-comp-hybrid");
    editorEl.value = "typing before modal"; editorEl.dispatch("input", { target: editorEl });
    eq(hybrid.dataset.hybridState, "typing", "input enters typing");

    const dialog = h.document.createElement("div");
    dialog.setAttribute("role", "dialog");
    dialog._rect = { width: 420, height: 280, top: 120, left: 200, right: 620, bottom: 400 };
    h.document.body.appendChild(dialog);
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    eq(host.hidden, true, "modal dialog occludes mascot host");

    dialog.remove();
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    eq(host.hidden, false, "closing dialog restores mascot host");
    eq(hybrid.dataset.hybridState, "idle", "restored mascot is idle, not stuck in typing");
  }

  // Scenario C: poke and peekaboo exit immediately to idle when prefers-reduced-motion flips true.
  {
    let reduced = false;
    const h = makeHarness(dom, sandbox => {
      vm.runInNewContext(uiSource, Object.assign(sandbox, { crypto: require("node:crypto").webcrypto, TextEncoder }), { filename: "ui.js" });
    });
    h.window.matchMedia = q => ({ matches: reduced && String(q).includes("prefers-reduced-motion") });
    h.document.defaultView = h.window;
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    h.mountComposer();
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    const host = h.document.getElementById("t3-comp-mascot-host");
    const hybrid = host.querySelector(".t3-comp-hybrid");
    const btn = host.querySelector(".t3-comp-mascot-btn");

    btn.dispatch("click", { target: btn });
    eq(hybrid.dataset.hybridState, "poke", "single click enters poke");
    reduced = true;
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    eq(hybrid.dataset.hybridState, "idle", "reduced-motion clears poke immediately");

    reduced = false;
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    btn.dispatch("click", { target: btn }); btn.dispatch("click", { target: btn }); btn.dispatch("click", { target: btn });
    eq(hybrid.dataset.hybridState, "peekaboo", "3 clicks enter peekaboo");
    reduced = true;
    for (const fn of h.eventHandlers.visible || []) fn({});
    await sleep(20);
    eq(hybrid.dataset.hybridState, "idle", "reduced-motion clears peekaboo immediately");
  }
});

// ---- V76: Single-column split tabs, draft dedup + risk fold Markdown cards, fan strip 3-style switcher ----
test("V76-01: dupHistory suppresses redundant primaryRow when no autopilot, preserves non-dup/handoff/autopilot, and polishes draft strip CSS", async t => {
  // Case A: history already has draft strip matching current suggested_reply -> no duplicate giant blue primary button.
  const dupTurns = [
    { id: 1, role: "user", text: "帮我导报表", createdAtMs: 1700000000000 },
    { id: 2, role: "assistant", text: "继续导报表", draftPrompt: "【大白话目标（可直接改）】把报表导出来", verdict: "missing_items", refs: [], createdAtMs: 1700000060000 },
  ];
  const hDup = await mounted((a, p) => {
    if (a.endsWith("chat:history")) return { ok: true, turns: dupTurns, total: dupTurns.length };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "继续导报表", refs: [], suggested_reply: "把报表导出来" }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  });
  t.after(() => hDup.instance.dispose());
  hDup.mountComposer(); openBubble(hDup); await sleep(40);
  setBubbleInput(hDup, "帮我导报表"); bubbleAction(hDup, "bubble-ask"); await flushRpc(); await sleep(40);
  const dupTray = bubble(hDup).querySelector(".t3-comp-pane-tray");
  ok(dupTray, "tray pane present");
  eq((dupTray.innerHTML.match(/class="t3-comp-draft-strip"/g) || []).length, 1, "exactly one compact draft strip in tray");
  eq(dupTray.querySelector('[data-bubble-action="primary"]'), null, "duplicate giant primary button suppressed when dupHistory && !autopilotSecs");
  excludes(dupTray.innerHTML, "t3-comp-bubble-primary");

  // Case B: non-dup draft (empty text so compact=false, not appended to history) keeps primaryRow.
  const hNonDup = await mounted((a, p) => {
    if (a.endsWith("chat:history")) return { ok: true, turns: dupTurns, total: dupTurns.length };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "", refs: [], suggested_reply: "先跑一次全量回归" }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  });
  t.after(() => hNonDup.instance.dispose());
  hNonDup.mountComposer(); openBubble(hNonDup); await sleep(40);
  click(hNonDup, "analyze"); await flushRpc(); await sleep(40);
  const nonDupTray = bubble(hNonDup).querySelector(".t3-comp-pane-tray");
  ok(nonDupTray?.querySelector('[data-bubble-action="primary"]'), "non-dup draft keeps primaryRow button");
  includes(nonDupTray.innerHTML, "一键填入：先跑一次全量回归");

  // Case B2: handoff draft matching history text still keeps primaryRow (dupHistory stays false when isHandoff).
  const strat = strategyFixture();
  const hOff = await mounted((a, p) => {
    if (a.endsWith("chat:history")) return { ok: true, turns: [{ id: 1, role: "assistant", text: "交底", draftPrompt: BRIEF_MARKDOWN }], total: 1 };
    if (a.endsWith("strategy:apply") && p.op === "packHandoff") return { ok: true, revision: 2, handoffPackage: BRIEF_MARKDOWN };
    if (a.includes(":strategy:")) return strat(a, p);
    return defaultRpc(a, p);
  });
  t.after(() => hOff.instance.dispose());
  hOff.mountComposer({ editorOpts: { text: "主框已有字" } }); openBubble(hOff); await sleep(30);
  bubbleAction(hOff, "view-steward"); await sleep(20);
  w3bClick(hOff, w3bBtn(hOff, "memory-pack-toggle", "data-rule-id", "rule-1"), "check rule-1"); await sleep(20);
  bubbleAction(hOff, "memory-pack-selected"); await sleep(50);
  bubbleAction(hOff, "view-chat"); await sleep(20);
  includes(bubble(hOff).querySelector(".t3-comp-pane-tray").innerHTML, 'data-bubble-action="primary"', "一键填入：战略卡交底包");

  // Case C: CSS assertion for soft blue left border on tray draft strip.
  const css = cssOf(hDup);
  includes(css, ".t3-comp-pane-tray .t3-comp-draft-strip{border:1px solid rgba(37,99,235,.18);border-left:3px solid #2563eb");

  // Case D: source-level guard ensuring exact condition !(dupHistory && !vm.autopilotSecs) protects handoff and autopilot.
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  includes(renderSrc, "!(dupHistory && !vm.autopilotSecs)");
});

test("V76-02: single-column split tabs (role=group, no role=tab), is-single-advice/chat isolation, calm compatibility, risk fold drawer, and XSS safety", async t => {
  const histTurns = [
    { id: 1, role: "user", text: "汇报进度", createdAtMs: 1700000000000 },
    { id: 2, role: "assistant", text: "结论：主体已完成\n## 进展与完成\n- 页面已通\n## 风险与边界 <script>alert(1)</script>\n- <img src=x onerror=alert(1)>\n## 下一步建议\n1. 收口测试\n- 补一条单测", draftPrompt: "【大白话目标（可直接改）】补一条单测", createdAtMs: 1700000060000 },
  ];
  const h = createHarness({ rpcHandler: w5bHistoryRpc(histTurns) });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {}); await sleep(30);
  openBubble(h); await flushRpc(); await sleep(40);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  const topSlot = root.querySelector(".t3-comp-topbar-slot");
  ok(root.classList.contains("is-form-single"), "single-column active");
  ok(root.classList.contains("is-single-chat") && !root.classList.contains("is-single-advice"), "starts in is-single-chat");

  const splitBar = topSlot.querySelector(".t3-comp-single-tabs");
  ok(splitBar, "single-column split bar rendered inside topbar-slot");
  eq(splitBar.getAttribute("role"), "group", "uses role=group, not role=tablist");
  eq(splitBar.querySelectorAll('[role="tab"]').length, 0, "must not place role=tab inside single-tabs");
  eq(topSlot.querySelectorAll('[role="tab"]').length, 4, "topbar preserves exactly 4 main tabs");

  const adviceTab = splitBar.querySelector('[data-bubble-action="view-advice"]');
  const chatTab = splitBar.querySelector('[data-bubble-action="single-pane-chat"]');
  ok(adviceTab && chatTab, "both split buttons present");
  eq(adviceTab.getAttribute("aria-pressed"), "false");
  eq(chatTab.getAttribute("aria-pressed"), "true");
  eq(adviceTab.getAttribute("data-advice-count"), "1", "amber count badge reflects pending advice");
  ok(adviceTab.classList.contains("is-has-advice"));

  const chatPane = root.querySelector(".t3-comp-pane-chat");
  const trayPane = root.querySelector(".t3-comp-pane-tray");
  eq(chatPane.hidden, false); eq(trayPane.hidden, false);
  includes(chatPane.innerHTML, 'class="t3-comp-chat-advice-link"', 'data-bubble-action="view-advice"', "待看建议 (1) →");

  // Markdown semantic headings, collapsible risk fold drawer, and strict XSS escaping.
  const chatHtml = chatPane.innerHTML;
  includes(chatHtml,
    '<h4 class="t3-comp-md-h is-progress">进展与完成</h4>',
    '<details class="t3-comp-fmt-fold"><summary class="t3-comp-fmt-fold-sum">',
    '<h4 class="t3-comp-md-h is-risk">风险与边界 &lt;script&gt;alert(1)&lt;/script&gt;</h4>',
    '&lt;img src=x onerror=alert(1)&gt;',
    '<h4 class="t3-comp-md-h is-decide">下一步建议</h4>',
    'class="t3-comp-md-sub"', 'class="t3-comp-md-num">1.'
  );
  excludes(chatHtml, "<script>", "<img src=x", "<details class=\"t3-comp-fmt-fold\" open");
  ok(chatHtml.indexOf("</details>") < chatHtml.indexOf("下一步建议"), "next ## heading closes the risk fold");

  // Leading risk heading (out.length === 0) must NOT fold, still gets is-risk tone.
  const leadRisk = formatCompanionBodyHtml("## 风险与边界\n- <svg onload=alert(1)>", s => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"));
  excludes(leadRisk, "t3-comp-fmt-fold", "<svg ");
  includes(leadRisk, '<h4 class="t3-comp-md-h is-risk">风险与边界</h4>', "&lt;svg onload=alert(1)&gt;");

  // Switch to advice tab -> root flips to is-single-advice; tray has "问问小人 →" back link (single-pane-chat).
  bubble(h).dispatch("click", { target: adviceTab }); await sleep(20);
  ok(root.classList.contains("is-single-advice") && !root.classList.contains("is-single-chat"), "flips to is-single-advice");
  eq(splitBar.querySelector('[data-bubble-action="view-advice"]').getAttribute("aria-pressed"), "true");
  eq(splitBar.querySelector('[data-bubble-action="single-pane-chat"]').getAttribute("aria-pressed"), "false");
  includes(trayPane.innerHTML, "对状态细节有疑问？", "问问小人 →", 'data-bubble-action="single-pane-chat"');
  const backBtn = trayPane.querySelector('[data-bubble-action="single-pane-chat"]');
  ok(backBtn, "tray exposes ask-buddy button");
  bubble(h).dispatch("click", { target: backBtn }); await sleep(20);
  ok(root.classList.contains("is-single-chat") && !root.classList.contains("is-single-advice"), "returns to is-single-chat");

  // Active riskAlert/discussion must survive single-pane-chat <-> view-advice switching (unlike explicit view-chat).
  const hRisk = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), riskAlert: phase2Alert };
    return defaultRpc(a, p);
  } });
  const origR = hRisk.document.createElement.bind(hRisk.document);
  hRisk.document.createElement = tag => v70AttachCssVarStyle(origR(tag));
  hRisk.window.innerWidth = 2081; hRisk.window.innerHeight = 1024; hRisk.document.defaultView = hRisk.window;
  hRisk.instance = await mountPlugin(hRisk); t.after(() => hRisk.instance.dispose());
  const mr = hRisk.mountComposer();
  mr.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  hRisk.fireWindow("resize", {}); await flushRpc(); await sleep(40);
  const rRoot = bubble(hRisk).querySelector(".t3-comp-bubble");
  ok(rRoot && rRoot.classList.contains("is-single-advice"), "riskAlert opens on advice pane");
  includes(rRoot.querySelector(".t3-comp-pane-tray").innerHTML, "discussion-submit");
  bubble(hRisk).dispatch("click", { target: rRoot.querySelector(".t3-comp-single-tabs").querySelector('[data-bubble-action="single-pane-chat"]') }); await sleep(20);
  ok(rRoot.classList.contains("is-single-chat") && !rRoot.classList.contains("is-single-advice"), "single-pane-chat switches to chat pane");
  bubble(hRisk).dispatch("click", { target: rRoot.querySelector(".t3-comp-single-tabs").querySelector('[data-bubble-action="view-advice"]') }); await sleep(20);
  ok(rRoot.classList.contains("is-single-advice"), "returns to advice pane");
  includes(rRoot.querySelector(".t3-comp-pane-tray").innerHTML, "discussion-submit");

  // Calm single-column: green calm dot + V71-03 expand toggle keeps tray visible via is-tray-expanded.
  const hCalm = createHarness();
  const origC = hCalm.document.createElement.bind(hCalm.document);
  hCalm.document.createElement = tag => v70AttachCssVarStyle(origC(tag));
  hCalm.window.innerWidth = 2081; hCalm.window.innerHeight = 1024; hCalm.document.defaultView = hCalm.window;
  hCalm.instance = await mountPlugin(hCalm); t.after(() => hCalm.instance.dispose());
  const mc = hCalm.mountComposer();
  mc.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  hCalm.fireWindow("resize", {}); await sleep(30);
  openBubble(hCalm); await flushRpc(); await sleep(30);
  const cRoot = bubble(hCalm).querySelector(".t3-comp-bubble");
  const cAdvice = cRoot.querySelector(".t3-comp-single-tabs").querySelector('[data-bubble-action="view-advice"]');
  ok(cAdvice.classList.contains("is-calm"), "calm state renders green dot modifier");
  eq(cAdvice.getAttribute("data-advice-count"), null, "calm state omits numeric badge");
  ok(cRoot.classList.contains("is-tray-calm"), "calm starts folded");
  bubble(hCalm).dispatch("click", { target: cRoot.querySelector('[data-bubble-action="tray-toggle"]') }); await sleep(20);
  eq(cRoot.classList.contains("is-tray-calm"), false);
  ok(cRoot.classList.contains("is-tray-expanded"), "expanding calm tray sets is-tray-expanded so CSS does not hide it");

  // CSS rules for single split tabs, exclusive height, calm toggle guard, dual/suggest hiding, and Markdown visuals.
  const css = cssOf(h);
  includes(css,
    ".t3-comp-single-tabs{display:none",
    ".t3-comp-bubble.is-form-single:not(.is-board-open) .t3-comp-single-tabs,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open) .t3-comp-single-tabs{display:flex}",
    ".t3-comp-bubble.is-form-suggest .t3-comp-single-tabs,.t3-comp-bubble.is-board-open .t3-comp-single-tabs{display:none}",
    ".t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-pane-tray,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-pane-tray{order:0;flex:1 1 0;height:auto;max-height:none;border-bottom:0;overflow:hidden}",
    ".t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-pane-chat,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-pane-chat{display:none}",
    ".t3-comp-bubble.is-form-single:not(.is-board-open).is-single-chat:not(.is-tray-calm):not(.is-tray-expanded) .t3-comp-pane-tray,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-chat:not(.is-tray-calm):not(.is-tray-expanded) .t3-comp-pane-tray{display:none}",
    ".t3-comp-fmt-fold", ".t3-comp-fmt-fold-body>.t3-comp-md-h:first-child{display:none}", ".t3-comp-md-h.is-progress", ".t3-comp-md-h.is-risk", ".t3-comp-md-h.is-decide"
  );
});

test("V76-03: settings page switches fan strip style (fan/step/ghost) via localStorage, live-updates host, stays enabled in remote mode, and ships 3-style CSS", async t => {
  const store = new Map();
  const makeFanHarness = (remote = false) => {
    const h = createHarness({ rpcHandler(a, p) {
      if (a === "companion:thread:state") {
        return {
          ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
          sync: { sequence: 21, state: "idle", changed: 0, blocked: 0 },
          tabSuggestion: {
            sequence: 21, text: "默认",
            directions: [
              { tag: "推进", tone: "green", label: "继续推进", prompt: "P0" },
              { tag: "优化", tone: "amber", label: "打磨细节", prompt: "P1" },
              { tag: "探讨", tone: "blue", label: "讨论方案", prompt: "P2" },
            ],
          },
        };
      }
      return defaultRpc(a, p);
    } });
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.localStorage = {
      getItem: k => store.has(k) ? store.get(k) : null,
      setItem: (k, v) => { store.set(k, String(v)); },
      removeItem: k => { store.delete(k); },
    };
    h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    if (remote) switchContext(h, { remote: true, environmentId: "env-r", projectId: "p1", worktreeId: "w1", threadId: "t1" });
    return h;
  };

  // Default invalid/empty storage narrows to "fan".
  store.set("t3-comp-fan-style-v1", "bogus");
  const h = makeFanHarness(false);
  const m = h.mountComposer();
  m.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);
  const fanHost = h.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(fanHost.getAttribute("data-fan-style"), "fan", "invalid saved value narrows to fan");

  // Open settings page and verify row order + 3 enabled buttons.
  openBubble(h); await sleep(20);
  navPage(h, "settings"); await flushRpc(); await sleep(20);
  const pageHtml = bubble(h).querySelector(".t3-comp-page-slot").innerHTML;
  ok(pageHtml.indexOf("小人外观") < pageHtml.indexOf("右侧建议条样式"), "row sits below 小人外观");
  includes(pageHtml, "切换小人右侧 3 方向建议的展示形态，实时生效", "扇形条", "阶梯条", "幽灵条");
  const btns = () => bubble(h).querySelectorAll('[data-bubble-action="studio-fan-style-set"]');
  deep(btns().map(b => b.getAttribute("data-fan-style")), ["fan", "step", "ghost"]);
  for (const b of btns()) eq(b.disabled, false, "fan style button never disabled");
  eq(btns().find(b => b.getAttribute("data-fan-style") === "fan").getAttribute("aria-pressed"), "true");

  const configBefore = rpcCalls(h, "config:set").length;
  bubble(h).dispatch("click", { target: btns().find(b => b.getAttribute("data-fan-style") === "ghost") }); await sleep(20);
  eq(store.get("t3-comp-fan-style-v1"), "ghost");
  eq(fanHost.getAttribute("data-fan-style"), "ghost", "live updates .t3-comp-fan-host immediately");
  eq(btns().find(b => b.getAttribute("data-fan-style") === "ghost").getAttribute("aria-pressed"), "true");
  eq(rpcCalls(h, "config:set").length, configBefore, "pure frontend localStorage switch sends zero config:set RPC");

  bubble(h).dispatch("click", { target: btns().find(b => b.getAttribute("data-fan-style") === "step") }); await sleep(20);
  eq(store.get("t3-comp-fan-style-v1"), "step");
  eq(fanHost.getAttribute("data-fan-style"), "step");

  // Re-mount persists "step", and remote mode keeps buttons enabled & functional.
  store.set("t3-comp-fan-style-v1", "ghost");
  const hr = makeFanHarness(true);
  const mr = hr.mountComposer();
  mr.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  hr.instance = await mountPlugin(hr); t.after(() => hr.instance.dispose());
  hr.fireWindow("resize", {}); await flushRpc(); await sleep(30);
  const rFanHost = hr.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(rFanHost.getAttribute("data-fan-style"), "ghost", "re-mount restores ghost from localStorage");
  openBubble(hr); await sleep(20);
  navPage(hr, "settings"); await flushRpc(); await sleep(20);
  const rBtns = hr.document.querySelectorAll('[data-bubble-action="studio-fan-style-set"]');
  for (const b of rBtns) eq(b.disabled, false, "remote mode keeps fan style buttons enabled");
  bubble(hr).dispatch("click", { target: rBtns.find(b => b.getAttribute("data-fan-style") === "step") }); await sleep(20);
  eq(store.get("t3-comp-fan-style-v1"), "step");
  eq(rFanHost.getAttribute("data-fan-style"), "step");

  // Exact CSS contract for step, ghost, dark mode, and motion guards (fan baseline untouched).
  const css = cssOf(h);
  includes(css,
    '.t3-comp-fan-item[data-fan-idx="0"]{transform:rotate(-11.5deg)}',
    '.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-ray{stroke-dasharray:2 5;opacity:.24}',
    "border-radius:9px", "width:2.5px", "width:3.5px", "--step-x:0px", "--step-x:10px", "--step-x:20px", "--step-x:30px",
    '.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-ray{stroke-dasharray:2 6;opacity:.22}',
    "background:transparent;backdrop-filter:none;-webkit-backdrop-filter:none",
    "border-bottom:1px solid rgba(24,24,27,.16)",
    "border-bottom:1px solid rgba(255,255,255,.2)",
    "box-shadow:none",
    '.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-tag::after{content:"·";margin-left:5px;opacity:.45;color:var(--t3-comp-secondary)}',
    "border-bottom:1.5px solid var(--fan-tone,#10b981)",
    ".t3-comp-motion-off .t3-comp-fan-host[data-fan-style] .t3-comp-fan-item",
    "@media (prefers-reduced-motion:reduce){.t3-comp-fan-item::before"
  );
});

test("V76-04: single source of truth binds hasPending and adviceCount across auto L1, empty-body draft, L2 countdown, grill, evidence/status, and calm", async t => {
  const mkSingle = async (rpcHandler, opts = {}) => {
    const h = createHarness({ rpcHandler });
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    const m = h.mountComposer(opts.composerOpts);
    m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    h.fireWindow("resize", {}); await flushRpc(); await sleep(30);
    return { h, m };
  };
  const assertNotCalm = (h, label) => {
    const root = bubble(h).querySelector(".t3-comp-bubble");
    const adviceBtn = root.querySelector(".t3-comp-single-tabs").querySelector('[data-bubble-action="view-advice"]');
    const tray = root.querySelector(".t3-comp-pane-tray");
    const chat = root.querySelector(".t3-comp-pane-chat");
    const cnt = Number(adviceBtn.getAttribute("data-advice-count"));
    ok(Number.isFinite(cnt) && cnt >= 1, `${label}: advice button has data-advice-count >= 1 (got ${adviceBtn.getAttribute("data-advice-count")})`);
    eq(adviceBtn.classList.contains("is-calm"), false, `${label}: advice button must NOT have .is-calm`);
    ok(adviceBtn.classList.contains("is-has-advice"), `${label}: advice button has .is-has-advice`);
    includes(chat.innerHTML, 'class="t3-comp-chat-advice-link"', "待看建议");
    excludes(tray.innerHTML, ">平稳</span>");
    includes(tray.innerHTML, "项待看");
  };

  // (a) Automatic supervision missing_items draft (never appended to chatTurns).
  {
    const { h } = await mkSingle((a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), protocolVersion: 3, authGeneration: 4, sessionRevision: 7, supervising: true, sync: { sequence: 9, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now(), rounds: 0, muted: false };
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "还差一条回归", refs: [], decision_kind: "fix_gap", suggested_reply: "补一条自动监工草稿" }, revision: 3, rounds: 1 };
      return defaultRpc(a, p);
    });
    await flushRpc(); await sleep(120);
    ok(rpcCalls(h, "analyze").length >= 1, "automatic supervision triggered companion:analyze");
    if (!bubble(h).querySelector(".t3-comp-bubble")) { openBubble(h); await sleep(30); }
    assertNotCalm(h, "auto-draft-not-in-turns");
  }

  // (b) Manual analyze returning empty text + draft (not in chatTurns).
  {
    const { h } = await mkSingle((a, p) => {
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "", refs: [], suggested_reply: "空正文手动草稿" }, revision: 3, rounds: 1 };
      return defaultRpc(a, p);
    });
    openBubble(h); await sleep(20);
    click(h, "analyze"); await flushRpc(); await sleep(30);
    assertNotCalm(h, "empty-body-draft");
  }

  // (c) L2 autopilot countdown draft preview in single-column mode.
  {
    const { h } = await m8AutopilotHarness(v3Execution);
    t.after(() => h.instance.dispose());
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    const sh = h.document.querySelector('[data-testid="composer"]') ?? h.mountComposer().shell;
    sh._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
    h.fireWindow("resize", {}); await sleep(220);
    const root = bubble(h).querySelector(".t3-comp-bubble");
    if (root && !root.classList.contains("is-form-single")) {
      const sBtn = root.querySelectorAll('[data-bubble-action="layout-form"]').find(b => b.getAttribute("data-form") === "single");
      if (sBtn) { bubble(h).dispatch("click", { target: sBtn }); await sleep(20); }
    }
    assertNotCalm(h, "L2-countdown");
  }

  // (d) Active /grill card in tray without chatTurns draft.
  {
    const reframe = { summary: "先把登录收口", goal: "邮箱登录", terms: [] };
    const { h } = await mkSingle((a, p) => {
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: w3bGrill({ step: "reframe", reframe }) };
      return defaultRpc(a, p);
    });
    openBubble(h); await flushRpc(); await sleep(30);
    assertNotCalm(h, "active-grill");
  }

  // (e) evidenceText / statusText in tray (no draft, no discussion, no grill).
  {
    const { h } = await mkSingle((a, p) => {
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "已核对完毕", refs: ["msg-1"], suggested_reply: null, primary_action: null }, revision: 3, rounds: 1 };
      if (a.endsWith("evidence")) return { ok: true, messages: [{ role: "user", text: "原话证据内容" }] };
      return defaultRpc(a, p);
    });
    openBubble(h); await sleep(20);
    click(h, "analyze"); await flushRpc(); await sleep(30);
    assertNotCalm(h, "refs-only");
    const evBtn = bubble(h).querySelector('[data-bubble-action="evidence"]');
    ok(evBtn, "evidence button present");
    bubble(h).dispatch("click", { target: evBtn }); await flushRpc(); await sleep(30);
    assertNotCalm(h, "evidence-text");
  }

  // (f) Truly calm state keeps .is-calm and omits data-advice-count and chat-head link.
  {
    const { h } = await mkSingle(defaultRpc);
    openBubble(h); await flushRpc(); await sleep(30);
    const root = bubble(h).querySelector(".t3-comp-bubble");
    const adviceBtn = root.querySelector(".t3-comp-single-tabs").querySelector('[data-bubble-action="view-advice"]');
    ok(adviceBtn.classList.contains("is-calm"), "truly calm keeps .is-calm");
    eq(adviceBtn.getAttribute("data-advice-count"), null, "truly calm omits data-advice-count");
    excludes(root.querySelector(".t3-comp-pane-chat").innerHTML, "t3-comp-chat-advice-link");
    includes(root.querySelector(".t3-comp-pane-tray").innerHTML, ">平稳</span>");
  }
});

test("V76-05: single-column /grill enters and stays on is-single-advice across suggest->single, grill-enter, grill-answer, grill-back, and grill-edit-decision", async t => {
  const store = new Map([["t3-comp-layout-form-v1", "suggest"]]);
  const reframe = { summary: "降噪三句：先把邮箱登录做成。", goal: "邮箱登录", terms: [{ raw: "用户体系", formal: "身份认证域" }] };
  const dec2 = { questionId: "q2", question: W3B_Q.question, choiceId: "o1", label: "邮箱验证码", customText: null };
  let sessionRev = 3, grillState = w3bGrill({ step: "idle" });
  let pendingGate = null;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), sessionRevision: sessionRev, grill: grillState };
    if (a.endsWith("grill:apply")) {
      if (pendingGate) await pendingGate.promise;
      if (p.op === "answer") grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1, dec2], spec: null, grillRevision: 8 });
      else if (p.op === "back") grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1], spec: null, grillRevision: 9 });
      else if (p.op === "editDecision") grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [], spec: null, grillRevision: 10 });
      return { ok: true, sessionRevision: ++sessionRev, grill: grillState };
    }
    if (a.endsWith(":analyze") && p.intent === "grill") {
      if (pendingGate) await pendingGate.promise;
      if (grillState.step === "idle") grillState = w3bGrill({ step: "reframe", reframe });
      else if (grillState.step === "reframe") grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: [W3B_DEC1] });
      else if (grillState.step === "question" && grillState.decisions.length >= 2) grillState = w3bGrill({ step: "review", currentQuestion: W3B_Q, decisions: [W3B_DEC1, dec2], spec: W3B_SPEC, grillRevision: 8 });
      else grillState = w3bGrill({ step: "question", currentQuestion: W3B_Q, decisions: grillState.decisions, spec: null, grillRevision: grillState.grillRevision });
      return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "拍板引导正文", refs: [], decision_kind: "ask_decision", suggested_reply: null, execution_intent: null, primary_action: null }, revision: 3, sessionRevision: ++sessionRev, rounds: 1, grill: grillState };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.localStorage = { getItem: k => store.has(k) ? store.get(k) : null, setItem: (k, v) => { store.set(k, String(v)); }, removeItem: k => { store.delete(k); } };
  h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {}); await sleep(30);
  openBubble(h); await flushRpc(); await sleep(30);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root.classList.contains("is-form-suggest"), "starts in suggest mode");
  setBubbleInput(h, "/grill 帮我拍板登录");
  bubbleAction(h, "bubble-ask"); await flushRpc(); await sleep(40);
  ok(root.classList.contains("is-form-single"), "auto-switched suggest -> single");
  ok(root.classList.contains("is-single-advice") && !root.classList.contains("is-single-chat"), "/grill reframe enters is-single-advice immediately");
  includes(root.querySelector(".t3-comp-pane-tray").innerHTML, "t3-comp-grill-card", "进入逐题拍板");

  const assertAdvice = label => {
    ok(root.classList.contains("is-single-advice") && !root.classList.contains("is-single-chat"), `${label}: stays on is-single-advice`);
    includes(root.querySelector(".t3-comp-pane-tray").innerHTML, "t3-comp-grill-card");
  };

  // grill-enter
  pendingGate = deferred();
  w3bClick(h, w3bBtn(h, "grill-enter"), "grill-enter"); await sleep(20);
  assertAdvice("grill-enter (inflight)");
  pendingGate.resolve(); pendingGate = null; await flushRpc(); await sleep(50);
  assertAdvice("grill-enter (done)");

  // grill-answer
  pendingGate = deferred();
  w3bClick(h, w3bBtn(h, "grill-answer", "data-choice-id", "o1"), "grill-answer"); await sleep(20);
  assertAdvice("grill-answer (inflight)");
  pendingGate.resolve(); pendingGate = null; await flushRpc(); await sleep(50);
  assertAdvice("grill-answer (done)");
  includes(root.querySelector(".t3-comp-pane-tray").innerHTML, "两周内上线邮箱登录");

  // grill-back
  pendingGate = deferred();
  bubbleAction(h, "grill-back"); await sleep(20);
  assertAdvice("grill-back (inflight)");
  pendingGate.resolve(); pendingGate = null; await flushRpc(); await sleep(50);
  assertAdvice("grill-back (done)");

  // grill-edit-decision
  pendingGate = deferred();
  w3bClick(h, w3bBtn(h, "grill-edit-decision"), "grill-edit-decision"); await sleep(20);
  assertAdvice("grill-edit-decision (inflight)");
  pendingGate.resolve(); pendingGate = null; await flushRpc(); await sleep(50);
  assertAdvice("grill-edit-decision (done)");
});

test("V76-06: persistent grill package_ready never hijacks single-column side-chat, board keepPage, or automatic supervision", async t => {
  const pkgGrill = w3bGrill({ step: "package_ready", handoffPackage: "交底包内容", grillRevision: 5 });
  // (a) Single-column normal side-chat & /btw stay on is-single-chat during and after request even with package_ready grill.
  {
    let gate = null;
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: pkgGrill };
      if (a.endsWith(":analyze")) {
        const done = () => ({ ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "普通侧聊回复正常展示", refs: [] }, revision: 3, rounds: 1, grill: pkgGrill });
        return gate ? gate.promise.then(done) : done();
      }
      return defaultRpc(a, p);
    } });
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    const m = h.mountComposer();
    m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
    h.fireWindow("resize", {}); await sleep(30);
    openBubble(h); await flushRpc(); await sleep(30);
    const root = bubble(h).querySelector(".t3-comp-bubble");
    ok(root.classList.contains("is-form-single"), "single-column active");
    bubbleAction(h, "single-pane-chat"); await sleep(20);
    ok(root.classList.contains("is-single-chat") && !root.classList.contains("is-single-advice"), "switched to side-chat");

    gate = deferred();
    setBubbleInput(h, "普通侧聊问题");
    bubbleAction(h, "bubble-ask"); await sleep(20);
    ok(root.classList.contains("is-single-chat") && !root.classList.contains("is-single-advice"), "normal side-chat inflight must stay on is-single-chat");
    gate.resolve(); gate = null; await flushRpc(); await sleep(40);
    ok(root.classList.contains("is-single-chat") && !root.classList.contains("is-single-advice"), "normal side-chat reply must stay on is-single-chat");
    includes(root.querySelector(".t3-comp-pane-chat").innerHTML, "普通侧聊回复正常展示");

    setBubbleInput(h, "/btw 顺便问一下");
    bubbleAction(h, "bubble-ask"); await flushRpc(); await sleep(40);
    ok(root.classList.contains("is-single-chat") && !root.classList.contains("is-single-advice"), "/btw must stay on is-single-chat");
  }

  // (b) Studio board page (arch) keeps board open (keepPage) when asking from bottom composer under package_ready grill.
  {
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: pkgGrill };
      if (a.endsWith("wiki:get")) return phase3Wiki();
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "看板下提问回复", refs: [] }, revision: 3, rounds: 1, grill: pkgGrill };
      return defaultRpc(a, p);
    } });
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    const m = h.mountComposer();
    m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
    h.fireWindow("resize", {}); await sleep(30);
    openBubble(h); await flushRpc(); await sleep(30);
    navPage(h, "arch"); await flushRpc(); await sleep(20);
    const root = bubble(h).querySelector(".t3-comp-bubble");
    ok(root.classList.contains("is-board-open"), "arch board open before ask");
    setBubbleInput(h, "架构页提问不该关看板");
    bubbleAction(h, "bubble-ask"); await flushRpc(); await sleep(40);
    ok(root.classList.contains("is-board-open"), "board page keepPage preserved under package_ready grill");
  }

  // (c) Background automatic supervision under package_ready grill never hijacks open board page or is-single-chat.
  {
    let autoGate = deferred();
    const h = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), protocolVersion: 3, authGeneration: 4, sessionRevision: 7, supervising: true, sync: { sequence: 9, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, lastMessageAtMs: Date.now(), rounds: 0, muted: false, grill: pkgGrill };
      if (a.endsWith("wiki:get")) return phase3Wiki();
      if (a.endsWith(":analyze")) return autoGate.promise.then(() => ({ ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "后台监工提示", refs: [], decision_kind: "fix_gap", suggested_reply: "补一条测试" }, revision: 3, rounds: 1, grill: pkgGrill }));
      return defaultRpc(a, p);
    } });
    const origCreate = h.document.createElement.bind(h.document);
    h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
    h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
    const m = h.mountComposer();
    m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
    h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
    h.fireWindow("resize", {}); await sleep(30);
    openBubble(h); await sleep(20);
    navPage(h, "arch"); await flushRpc(); await sleep(20);
    const root = bubble(h).querySelector(".t3-comp-bubble");
    ok(root.classList.contains("is-board-open"), "arch board open before auto supervision settles");
    autoGate.resolve(); await flushRpc(); await sleep(80);
    ok(rpcCalls(h, "analyze").length >= 1, "automatic supervision ran");
    ok(root.classList.contains("is-board-open"), "automatic supervision must not hijack open Studio board page");
  }
});

test("V76-07: single-column is-single-advice surfaces loading/cancel and role=alert error in tray without duplicating in dual mode", async t => {
  const reframe = { summary: "先确认登录方案", goal: "邮箱登录", terms: [] };
  const q1 = { id: "q1", index: 1, total: 2, prompt: "登录方式？", options: [{ id: "o1", label: "邮箱" }] };
  let grillState = w3bGrill({ step: "reframe", reframe, grillRevision: 1 });
  let pendingGate = null;
  let failNext = false;
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), grill: grillState };
    if (a.endsWith("grill:apply")) return { ok: true, grill: grillState };
    if (a.endsWith(":analyze")) {
      if (failNext) return { ok: false, code: "CLI_NOT_FOUND", error: "raw-muse-missing" };
      const finish = () => {
        grillState = w3bGrill({ step: "question", reframe, currentQuestion: q1, grillRevision: 2 });
        return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "missing_items", text: "进入逐题拍板", refs: [] }, revision: 3, rounds: 1, grill: grillState };
      };
      return pendingGate ? pendingGate.promise.then(finish) : finish();
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {}); await sleep(30);
  openBubble(h); await flushRpc(); await sleep(30);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  const tray = root.querySelector(".t3-comp-pane-tray");
  const chat = root.querySelector(".t3-comp-pane-chat");
  ok(root.classList.contains("is-form-single"), "single-column active");
  bubbleAction(h, "view-advice"); await sleep(20);
  ok(root.classList.contains("is-single-advice"), "on is-single-advice");

  // (a) Inflight loading + cancel button render strictly inside tray (single copy), and clicking cancel aborts.
  pendingGate = deferred();
  w3bClick(h, w3bBtn(h, "grill-enter"), "grill-enter"); await sleep(20);
  const cancelBtn = tray.querySelector('[data-bubble-action="bubble-cancel"]');
  ok(cancelBtn, "tray renders bubble-cancel during inflight grill in is-single-advice");
  includes(tray.innerHTML, "t3-comp-bubble-loading");
  eq(root.querySelectorAll('[data-bubble-action="bubble-cancel"]').length, 1, "exactly one bubble-cancel button (no duplicate)");
  eq(chat.querySelectorAll('[data-bubble-action="bubble-cancel"]').length, 0, "hidden chat omits duplicate bubble-cancel");
  bubble(h).dispatch("click", { target: cancelBtn }); await sleep(30);
  eq(tray.querySelector('[data-bubble-action="bubble-cancel"]'), null, "clicking tray bubble-cancel clears loading");
  pendingGate.resolve(); pendingGate = null; await flushRpc(); await sleep(30);

  // (b) Error during /grill renders role="alert" strictly inside tray (single copy).
  failNext = true;
  w3bClick(h, w3bBtn(h, "grill-enter"), "grill-enter-fail"); await flushRpc(); await sleep(40);
  const countAlerts = html => (html.match(/role="alert"/g) || []).length;
  eq(countAlerts(tray.innerHTML), 1, "tray renders role=alert error banner in is-single-advice");
  includes(tray.innerHTML, 'class="t3-comp-bubble-error" role="alert"');
  eq(countAlerts(chat.innerHTML), 0, "hidden chat omits duplicate role=alert");
  eq(countAlerts(root.innerHTML), 1, "exactly one role=alert in single-advice");

  // (c) Synthetic dual layout moves role="alert" back to chat pane with ZERO duplicate in tray.
  const dualBtn = h.document.createElement("button"); dualBtn.setAttribute("data-bubble-action", "layout-form"); dualBtn.setAttribute("data-form", "dual");
  bubble(h).dispatch("click", { target: dualBtn }); await sleep(20);
  ok(root.classList.contains("is-form-dual"), "switched to dual mode");
  eq(countAlerts(tray.innerHTML), 0, "dual mode tray must NOT duplicate role=alert");
  eq(countAlerts(chat.innerHTML), 1, "dual mode chat renders the single role=alert");
  eq(countAlerts(root.innerHTML), 1, "dual mode total role=alert === 1");
});

// ---- V77: Demo 2-tier topbar + light cards, Prompt Enrich workspace, Muse anti-runaway spin ----
test("V77-01: two-tier Demo topbar, 3 view pills (role=group), 6 nav tabs in subbar, suggest form-seg swap, and light-card CSS", async t => {
  const histTurns = [
    { id: 1, role: "user", text: "现在进度", createdAtMs: 1700000000000 },
    { id: 2, role: "assistant", text: "结论：已完成核心\n1. 页面重构\n- 留白清爽\n## 风险与边界\n- 零嵌套", draftPrompt: "【大白话目标（可直接改）】确认收尾", createdAtMs: 1700000060000 },
  ];
  const h = createHarness({ rpcHandler: w5bHistoryRpc(histTurns) });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.fireWindow("resize", {}); await sleep(30);
  openBubble(h); await flushRpc(); await sleep(40);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  const topSlot = root.querySelector(".t3-comp-topbar-slot");
  const topbar = topSlot.querySelector(".t3-comp-topbar");
  const subbar = topSlot.querySelector(".t3-comp-subbar");
  ok(topbar && subbar, "both .t3-comp-topbar and .t3-comp-subbar present inside topbar-slot");
  ok(topSlot.innerHTML.indexOf("t3-comp-topbar") < topSlot.innerHTML.indexOf("t3-comp-subbar"), "topbar precedes subbar");

  const splitBar = topbar.querySelector(".t3-comp-single-tabs");
  ok(splitBar, "3-pill view switcher sits in Row 1 .t3-comp-topbar");
  eq(splitBar.getAttribute("role"), "group", "single-tabs uses role=group");
  eq(splitBar.querySelectorAll('[role="tab"]').length, 0, "no role=tab inside single-tabs");
  deep(
    splitBar.querySelectorAll("[data-bubble-action]").map(el => el.getAttribute("data-bubble-action")),
    ["view-advice", "single-pane-chat", "view-enrich"],
    "Row 1 exposes Advice / Side-chat / Enrich pills",
  );
  includes(splitBar.innerHTML, "建议与拍板", "侧边私聊", "补充提示词");
  eq(topbar.querySelector(".t3-comp-form-seg"), null, "single mode puts form-seg in subbar, not Row 1");

  includes(subbar.innerHTML, "只读上下文");
  const navTabs = subbar.querySelectorAll('[role="tab"]');
  eq(navTabs.length, 4, "subbar keeps exactly 4 role=tab nav items");
  eq(topSlot.querySelectorAll('[role="tab"]').length, 4, "total role=tab stays exactly 4");
  const formSeg = subbar.querySelector(".t3-comp-form-seg");
  ok(formSeg, "form-seg lives in Row 2 subbar in single mode");
  deep(formSeg.querySelectorAll('[data-bubble-action="layout-form"]').map(el => el.getAttribute("data-form")), ["suggest", "single"]);

  // Legacy dual still keeps Row 1 enrich entry visible; suggest mode hides subbar and keeps form-seg in Row 1.
  const dualCompatBtn = h.document.createElement("button"); dualCompatBtn.setAttribute("data-bubble-action", "layout-form"); dualCompatBtn.setAttribute("data-form", "dual");
  bubble(h).dispatch("click", { target: dualCompatBtn }); await sleep(20);
  ok(root.classList.contains("is-form-dual"));
  ok(topSlot.querySelector(".t3-comp-dual-title"), "dual mode renders companion split title");
  ok(topSlot.querySelector(".t3-comp-single-tabs").querySelector('[data-bubble-action="view-enrich"]'), "dual mode keeps enrich button in Row 1");
  bubble(h).dispatch("click", { target: topSlot.querySelector('[data-form="suggest"]') }); await sleep(20);
  ok(root.classList.contains("is-form-suggest"));
  ok(topSlot.querySelector(".t3-comp-topbar").querySelector(".t3-comp-form-seg"), "suggest mode moves form-seg to Row 1 so user is not trapped");
  eq(topSlot.querySelectorAll(".t3-comp-form-seg").length, 1, "zero duplicate form-seg");

  const css = cssOf(h);
  includes(css,
    ".t3-comp-bubble.is-form-suggest .t3-comp-subbar{display:none}",
    ".t3-comp-subbar{height:32px",
    ".t3-comp-md-sub{padding:3px 0;border:0;border-radius:0;background:transparent",
  );
  const lightCss = css.replace(/@media\s*\([^)]+\)\s*\{(?:[^{}]|\{[^{}]*\})*\}/g, "");
  const draftPrimary = lightCss.match(/\.t3-comp-draft-card-btn\.is-primary\{([^}]*)\}/)?.[1] ?? "";
  includes(draftPrimary, "height:20px", "font-size:10.5px", "box-shadow:none", "background:#2563eb", "color:#fff");
  excludes(draftPrimary, "linear-gradient");

  // String renderer (renderBubbleMarkup) stays in parity with DOM shell.
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  ok(renderSrc.includes("renderBubbleTopMarkup") && !renderSrc.includes("renderSingleSplitBar(viewVm"), "string path avoids duplicate single-tabs bar");
});

test("V77-02: Prompt Enrich workspace (dual entry, 3 presets, 3+2 5-variant + purple CSS + XSS + fill-only/copy, 3-variant compat, legacy fallback, cancel/alert, 31-file budget)", async t => {
  const dir = path.join(REPO, "hud-ui/src/companion");
  const files = fs.readdirSync(dir).filter(f => f.endsWith(".ts")).sort();
  eq(files.length, 31, "prompt-enrich.ts brings companion/*.ts to 31");
  ok(files.includes("prompt-enrich.ts"), "prompt-enrich.ts exists");
  for (const file of files) {
    const cap = file === "index.ts" ? 320 : file === "wiki-panel.ts" ? 450 : 500;
    const lines = compSrc(file).split("\n").length;
    ok(lines <= cap, `${file} has ${lines} lines > ${cap}`);
  }

  let mode = "new"; // new | old3 | legacy | fail | hang
  let pendingGate = null;
  let lastRewritePayload = null;
  const evilEnrich = {
    summary: "已补全 3 个盲区 <script>alert(1)</script>",
    gaps: [
      { category: "回滚", text: "补齐旧版备份说明 <img src=x onerror=alert(2)>" },
      { category: "边界", point: "明确不动存量数据" },
    ],
    variants: [
      { id: "recommended", tone: "green", label: "稳妥落地", focus: "最小改动", prompt: "请稳妥完成目标，不碰无关模块。<script>x</script>" },
      { id: "rigorous", tone: "amber", label: "严谨防漏", focus: "补齐反例", prompt: "请先列反例和验收单测，再改动。" },
      { id: "quick", tone: "blue", label: "精简快验", focus: "快速闭环", prompt: "只做关键验证并汇报结果。" },
      { id: "poteto1", tone: "purple", label: "土豆姐变种一 <b>x</b>", focus: "先删后加", prompt: "先删多余状态，再完成需求。<svg onload=1>" },
      { id: "poteto2", tone: "violet", focus: "极端边界", prompt: "列齐隐性雷区并实跑证伪。" },
      { id: "extra6", tone: "green", label: "超额第 6 稿", prompt: "应被截断到 5 张卡片。" },
    ],
  };
  const old3Enrich = {
    summary: "旧版 3 稿兼容",
    gaps: [{ category: "边界", text: "保持接口稳定" }],
    variants: evilEnrich.variants.slice(0, 3),
  };
  const h = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("status")) return { ...defaultRpc(a, p), protocolVersion: 3, schemaVersion: 3, features: { privateMemory: true, grill: true, executionPermit: true, promptEnrich: mode !== "legacy" } };
    if (a.endsWith(":rewrite")) {
      lastRewritePayload = p;
      if (mode === "fail") return { ok: false, code: "CLI_NOT_FOUND", error: "missing" };
      if (mode === "hang") return pendingGate.promise;
      if (mode === "legacy") return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "旧版改写", suggested_reply: "旧版可用指令稿", refs: [] }, revision: 3 };
      if (mode === "old3") return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "旧 3 稿", refs: [] }, enrich: old3Enrich, revision: 3 };
      return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "已补全", refs: [] }, enrich: evilEnrich, revision: 3 };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2081; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await sleep(30);
  openBubble(h); await flushRpc(); await sleep(30);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  const tray = root.querySelector(".t3-comp-pane-tray");
  const chat = root.querySelector(".t3-comp-pane-chat");
  // Calm tray still exposes the entry strip.
  includes(tray.innerHTML, 'data-bubble-action="view-enrich"', "补充提示词");

  // Open via Row 1 pill -> root gets .is-enrich-open, NOT .is-tray-calm, workspace strictly in tray.
  const enrichTopBtn = root.querySelector(".t3-comp-topbar").querySelector('[data-bubble-action="view-enrich"]');
  bubble(h).dispatch("click", { target: enrichTopBtn }); await sleep(20);
  ok(root.classList.contains("is-enrich-open"), "is-enrich-open set on root");
  eq(root.classList.contains("is-tray-calm"), false, "enrich view must never collapse under is-tray-calm");
  eq(root.querySelector(".t3-comp-topbar").querySelector('[data-bubble-action="view-enrich"]').getAttribute("aria-pressed"), "true");
  includes(tray.innerHTML, 'data-enrich-input="true"', 'data-bubble-action="enrich-run"', 'data-bubble-action="enrich-clear"', "加新功能防漏", "重构防回归", "复杂 Bug 排障", "补全出稿（含土豆姐 2 变种）");
  excludes(tray.innerHTML, "出 3 稿");
  excludes(chat.innerHTML, "t3-comp-enrich-input", "enrich-fill", "填入主框");

  // Click preset -> populates textarea; run new daemon enrich.
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-preset"]') }); await sleep(20);
  const ta = tray.querySelector('[data-enrich-input="true"]');
  ok(ta && ta.value.length > 8, "preset fills textarea");
  const customVal = "我想加一个导出报表按钮";
  ta.value = customVal;
  bubble(h).dispatch("input", { target: ta });
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-run"]') }); await flushRpc(); await sleep(40);
  eq(lastRewritePayload?.mode, "enrich", "new daemon sends mode=enrich");
  eq(lastRewritePayload?.variantMode, "enrich5", "default enrich sends variantMode=enrich5");
  eq(lastRewritePayload?.skillIntent, undefined, "default enrich omits skillIntent");
  eq(lastRewritePayload?.text, customVal, "typed text sent to rewrite");
  includes(tray.innerHTML, "已补全 3 个盲区 &lt;script&gt;alert(1)&lt;/script&gt;", "&lt;img src=x onerror=alert(2)&gt;", "明确不动存量数据", "稳妥落地", "严谨防漏", "精简快验", "土豆姐变种一 &lt;b&gt;x&lt;/b&gt;", "土豆姐变种二", "&lt;svg onload=1&gt;", "回滚", "边界", "t3-comp-enrich-card is-green", "t3-comp-enrich-card is-amber", "t3-comp-enrich-card is-blue", "t3-comp-enrich-card is-purple", "t3-comp-enrich-card is-violet", "t3-comp-tag purple", "t3-comp-tag violet");
  includes(cssOf(h),
    ".t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-split-body{display:flex;flex-direction:column}",
    ".t3-comp-bubble.is-right-dock.is-stacked.is-enrich-open:not(.is-board-open) .t3-comp-pane-tray{display:flex;order:0;flex:1 1 0;height:auto;max-height:none;border-bottom:0;overflow:hidden}",
    ".t3-comp-bubble.is-form-single .t3-comp-ctx-label,.t3-comp-bubble.is-right-dock.is-stacked .t3-comp-ctx-label{display:none}",
    ".t3-comp-enrich-card.is-purple{border-left-color:#a855f7}",
    ".t3-comp-enrich-card.is-violet{border-left-color:#7c3aed}",
    ".t3-comp-tag.purple{background:rgba(168,85,247,.12);color:#7e22ce}",
    ".t3-comp-tag.violet{background:rgba(124,58,237,.12);color:#6d28d9}",
    ".t3-comp-tag.purple{background:rgba(192,132,252,.18);color:#d8b4fe}",
    ".t3-comp-tag.violet{background:rgba(167,139,250,.2);color:#c4b5fd}");
  excludes(tray.innerHTML, "<script>", "<img src=x", "<b>x</b>", "<svg onload", "超额第 6 稿");
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 5, "5 variant cards rendered (6th truncated)");
  eq((tray.innerHTML.match(/class="t3-comp-enrich-fold" open>/g) || []).length, 1, "only first variant expanded by default");

  // Fill-only & Copy.
  const dispBefore = m.calls.dispatch.length;
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-fill"]') }); await flushRpc(); await sleep(20);
  eq(m.calls.dispatch.length, dispBefore + 1, "enrich-fill inserts into main composer");
  includes(m.calls.dispatch.at(-1).text, "请稳妥完成目标");
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-copy"]') }); await flushRpc(); await sleep(20);
  ok(h.copied.some(c => c.includes("请稳妥完成目标")), "enrich-copy copies variant prompt");

  // Direct render check: busy state disables enrich-fill and enrich-copy buttons even if enrichResult is passed.
  const { renderEnrichWorkspaceHtml } = require("../hud-ui/src/companion/prompt-enrich.ts");
  const busyHtml = renderEnrichWorkspaceHtml({
    tone: "ok", title: "x", body: "", routeLabel: "", draftPrompt: null, refs: [], primaryLabel: "", secondaryLabel: "", statusText: null, evidenceText: null, showDraftPreview: false,
    busy: true, loadingText: "生成中…", enrichDraft: "x", enrichResult: { summary: "s", gaps: [], variants: [{ tone: "purple", title: "t", focus: "f", prompt: "p" }] },
  }, { tr: zh => zh, esc: v => String(v) });
  ok(/data-bubble-action="enrich-fill"[^>]* disabled/.test(busyHtml), "enrich-fill disabled while busy");
  ok(/data-bubble-action="enrich-copy"[^>]* disabled/.test(busyHtml), "enrich-copy disabled while busy");

  // Cross-mode regression (P1): 5 normal cards -> /wish hang clears old cards immediately; cancel & fail leave zero stale cards.
  const oldFillBtn = tray.querySelector('[data-bubble-action="enrich-fill"]');
  const oldCopyBtn = tray.querySelector('[data-bubble-action="enrich-copy"]');
  const dispBeforeSwitch = m.calls.dispatch.length, copiedBeforeSwitch = h.copied.length;
  mode = "hang"; pendingGate = deferred();
  submitBubble(h, setBubbleInput(h, "/wish 新需求")); await sleep(20);
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 0, "switching to /wish clears old 5 cards immediately while loading");
  eq(tray.querySelectorAll('[data-bubble-action="bubble-cancel"]').length, 1, "single cancel button in tray during /wish hang");
  bubble(h).dispatch("click", { target: oldFillBtn }); await flushRpc();
  bubble(h).dispatch("click", { target: oldCopyBtn }); await flushRpc();
  eq(m.calls.dispatch.length, dispBeforeSwitch, "stale enrich-fill cannot fill old card during loading");
  eq(h.copied.length, copiedBeforeSwitch, "stale enrich-copy cannot copy old card during loading");
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="bubble-cancel"]') }); await sleep(20);
  eq(tray.querySelector('[data-bubble-action="bubble-cancel"]'), null, "cancel clears /wish loading");
  pendingGate.resolve({ ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "late", refs: [] }, enrich: evilEnrich });
  await flushRpc(); await sleep(20);
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 0, "cancelled /wish leaves zero stale cards");

  // Re-populate 5 cards, then /wish failure leaves zero stale cards next to new enrichDraft.
  mode = "new";
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-run"]') }); await flushRpc(); await sleep(30);
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 5, "re-populated 5 cards before failure test");
  mode = "fail";
  submitBubble(h, setBubbleInput(h, "/wish 失败切换")); await flushRpc(); await sleep(30);
  eq((tray.innerHTML.match(/role="alert"/g) || []).length, 1, "single alert in tray after /wish fail");
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 0, "failed /wish leaves zero stale cards");
  eq(tray.querySelector('[data-enrich-input="true"]').value, "失败切换", "new enrichDraft retained after failure");

  // armory-nudge carries non-slash askDraft into /wish poteto2.
  mode = "new";
  setBubbleInput(h, "优化导出速度");
  const nudgeBtn = h.document.createElement("button");
  nudgeBtn.setAttribute("data-bubble-action", "armory-nudge");
  nudgeBtn.setAttribute("data-armory-intent", "bot:wish");
  bubble(h).dispatch("click", { target: nudgeBtn }); await flushRpc(); await sleep(30);
  eq(lastRewritePayload?.variantMode, "poteto2", "armory-nudge bot:wish uses poteto2");
  eq(lastRewritePayload?.skillIntent, "bot:wish", "armory-nudge passes bot:wish");
  eq(lastRewritePayload?.text, "优化导出速度", "armory-nudge carries non-slash askDraft");

  // Backward compatibility: daemon returning 3 variants still renders cleanly.
  mode = "old3";
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-run"]') }); await flushRpc(); await sleep(30);
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 3, "3-variant daemon response renders 3 cards");
  includes(tray.innerHTML, "旧版 3 稿兼容", "稳妥落地", "严谨防漏", "精简快验");

  // Clear resets draft & result.
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-clear"]') }); await sleep(20);
  eq(tray.querySelector('[data-enrich-input="true"]').value, "");
  eq((tray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 0);

  // Inflight cancel renders single bubble-cancel inside tray.
  mode = "hang"; pendingGate = deferred();
  const ta2 = tray.querySelector('[data-enrich-input="true"]');
  ta2.value = "测试取消"; bubble(h).dispatch("input", { target: ta2 });
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-run"]') }); await sleep(20);
  eq(tray.querySelectorAll('[data-bubble-action="bubble-cancel"]').length, 1, "single cancel button in tray");
  eq(chat.querySelectorAll('[data-bubble-action="bubble-cancel"]').length, 0, "no duplicate cancel in chat");
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="bubble-cancel"]') }); await sleep(20);
  eq(tray.querySelector('[data-bubble-action="bubble-cancel"]'), null, "cancel clears loading");
  pendingGate.resolve({ ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "late", refs: [] } });
  await flushRpc(); await sleep(20);

  // Error renders single role=alert in tray.
  mode = "fail";
  const ta3 = tray.querySelector('[data-enrich-input="true"]');
  ta3.value = "测试报错"; bubble(h).dispatch("input", { target: ta3 });
  bubble(h).dispatch("click", { target: tray.querySelector('[data-bubble-action="enrich-run"]') }); await flushRpc(); await sleep(30);
  eq((tray.innerHTML.match(/role="alert"/g) || []).length, 1, "single alert in tray");
  eq((chat.innerHTML.match(/role="alert"/g) || []).length, 0, "zero duplicate alert in chat");

  // Legacy daemon (promptEnrich=false): omits mode=enrich/variantMode/skillIntent, wraps suggested_reply into 1 variant + notice.
  mode = "legacy";
  h.instance.dispose();
  const hLeg = createHarness({ rpcHandler(a, p) {
    if (a.endsWith("status")) return { ...defaultRpc(a, p), protocolVersion: 3, schemaVersion: 3, features: { privateMemory: true, grill: true, executionPermit: true, promptEnrich: false } };
    if (a.endsWith(":rewrite")) { lastRewritePayload = p; return { ok: true, analysis: { type: "Final", schema_version: 3, verdict: "complete", text: "旧版改写", suggested_reply: "旧版可用指令稿", refs: [] }, revision: 3 }; }
    return defaultRpc(a, p);
  } });
  const origLeg = hLeg.document.createElement.bind(hLeg.document);
  hLeg.document.createElement = tag => v70AttachCssVarStyle(origLeg(tag));
  hLeg.window.innerWidth = 2081; hLeg.window.innerHeight = 1024; hLeg.document.defaultView = hLeg.window;
  const ml = hLeg.mountComposer();
  ml.shell._rect = { width: 736, height: 144, top: 860, right: 1541, bottom: 1004, left: 805, x: 805, y: 860 };
  hLeg.instance = await mountPlugin(hLeg); t.after(() => hLeg.instance.dispose());
  hLeg.fireWindow("resize", {}); await sleep(30);
  openBubble(hLeg); await flushRpc(); await sleep(30);
  bubbleAction(hLeg, "view-enrich"); await sleep(20);
  const legTray = bubble(hLeg).querySelector(".t3-comp-pane-tray");
  const lta = legTray.querySelector('[data-enrich-input="true"]');
  lta.value = "帮我补全"; bubble(hLeg).dispatch("input", { target: lta });
  bubble(hLeg).dispatch("click", { target: legTray.querySelector('[data-bubble-action="enrich-run"]') }); await flushRpc(); await sleep(30);
  eq(lastRewritePayload?.mode, undefined, "legacy daemon must not receive mode=enrich");
  eq(lastRewritePayload?.variantMode, undefined, "legacy daemon must not receive variantMode");
  eq(lastRewritePayload?.skillIntent, undefined, "legacy daemon must not receive skillIntent");
  includes(legTray.innerHTML, "当前后台为旧版，升级后自动开启多方向（含土豆姐 2 变种）防漏分析", "旧版可用指令稿");
  eq((legTray.innerHTML.match(/class="t3-comp-enrich-card is-/g) || []).length, 1, "legacy fallback produces 1 usable card");
});

test("V77-03: Muse anti-runaway redline (|translateX| <= 10px) and in-place 4-way spin replacing stroll", () => {
  const stylesSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/styles.ts"), "utf8");
  const hybridSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/muse-hybrid.ts"), "utf8");
  const m25Blocks = stylesSrc.match(/const MASCOT_HYBRID_RULES[\s\S]*?\];/)?.[0] ?? "";
  ok(m25Blocks.length > 0, "MASCOT_HYBRID_RULES found");
  for (const m of m25Blocks.matchAll(/translate(?:3d|X)\(\s*(-?\d+(?:\.\d+)?)px/g)) {
    ok(Math.abs(Number(m[1])) <= 10, `MASCOT_HYBRID_RULES horizontal shift ${m[0]} exceeds 10px redline`);
  }
  excludes(stylesSrc, "translate3d(-112px", "translate3d(-56px", "t3-comp-h-m25-ia-stroll", 'data-idle-act="stroll"');
  excludes(hybridSrc, '"stroll"');
  includes(hybridSrc, '"spin"');
  includes(m25Blocks,
    '[data-hybrid-state="idle"][data-idle-act="spin"]',
    "@keyframes t3-comp-h-m25-ia-spin{",
    "t3-comp-h-m25-sp-sr", "t3-comp-h-m25-sp-back", "t3-comp-h-m25-sp-sl",
  );
  const spinRot = [...(m25Blocks.match(/@keyframes t3-comp-h-m25-ia-spin\{[^}]*\}/)?.[0] ?? "").matchAll(/rotateY\((-?\d+(?:\.\d+)?)deg\)/g)];
  for (const m of spinRot) ok(Math.abs(Number(m[1])) <= 18, `spin rotateY(${m[1]}deg) must stay <= 18deg`);
  eq((hybridSrc.match(/\.innerHTML =/g) || []).length, 1, "muse-hybrid keeps strictly 1 innerHTML assignment");
});

test("V77-04: suggest panel anchors 12px right of mascot with obstacle clamping and clears in above mode", async t => {
  const h = createHarness();
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 2400;
  h.window.innerHeight = 1080;
  h.document.defaultView = h.window;
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 144, top: 900, right: 1541, bottom: 1044, left: 805, x: 805, y: 900 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  eq(host.dataset.bubblePlacement, "right");
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "835px");
  eq(host.style.getPropertyValue("--t3-comp-suggest-left"), "1553px", "wide viewport places suggest 12px right of mascot instead of right edge");

  const aside = h.document.createElement("aside");
  aside.setAttribute("aria-label", "会话详情");
  aside.setAttribute("role", "region");
  aside._rect = { width: 320, height: 1080, top: 0, right: 2370, bottom: 1080, left: 2050, x: 2050, y: 0 };
  h.document.body.appendChild(aside);
  m.shell._rect = { width: 736, height: 144, top: 900, right: 1400, bottom: 1044, left: 664, x: 664, y: 900 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.style.getPropertyValue("--t3-comp-suggest-left"), "1412px", "obstacle with room keeps suggest 12px right of mascot and left of obstacle");
  ok(1412 + 580 <= 2038, "suggest right edge clears obstacle gutter");

  aside._rect = { width: 280, height: 1080, top: 0, right: 2069, bottom: 1080, left: 1789, x: 1789, y: 0 };
  h.window.innerWidth = 2081;
  m.shell._rect = { width: 736, height: 144, top: 900, right: 1541, bottom: 1044, left: 805, x: 805, y: 900 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.style.getPropertyValue("--t3-comp-right-w"), "516px");
  eq(host.style.getPropertyValue("--t3-comp-suggest-left"), "1553px", "tight obstacle still avoids overlapping mascot and clamps within viewport");
  ok(1553 + 516 === 2081 - 12, "tight obstacle clamps right edge to vw - 12");

  aside.remove();
  h.window.innerWidth = 1100;
  m.shell._rect = { width: 600, height: 80, top: 500, right: 900, bottom: 580, left: 300, x: 300, y: 500 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.dataset.bubblePlacement, "above");
  eq(host.style.getPropertyValue("--t3-comp-suggest-left"), "", "above-mascot clears --t3-comp-suggest-left");

  const css = cssOf(h);
  const ruleBody = sel => {
    const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return css.match(new RegExp(`${escaped}\\{([^}]*)\\}`))?.[1] ?? "";
  };
  const aboveBase = ".t3-comp-bubble.is-wide.is-above-mascot:not(.is-form-suggest) .t3-comp-armory-menu";
  const rightBase = ".t3-comp-bubble.is-wide.is-right-dock:not(.is-form-suggest) .t3-comp-armory-menu";
  const aboveSingle = ".t3-comp-bubble.is-wide.is-above-mascot.is-form-single .t3-comp-armory-menu";
  const rightSingle = ".t3-comp-bubble.is-wide.is-right-dock.is-form-single .t3-comp-armory-menu";
  const suggestHandle = ".t3-comp-bubble.is-form-suggest .t3-comp-resize-handle";
  includes(ruleBody(aboveSingle), "max-height:max(68px,min(180px,calc(min(372px,max(260px,calc(var(--t3-comp-above-max-h,calc(100vh - 240px)) * 0.6))) - 192px)))");
  includes(ruleBody(rightSingle), "max-height:max(120px,min(320px,calc(min(560px,max(320px,calc((100vh - 66px) * 0.6))) - 192px)))");
  includes(ruleBody(suggestHandle), "display:none");
  ok(css.indexOf(aboveSingle) > css.indexOf(aboveBase) && css.indexOf(aboveBase) >= 0, "above single armory cap overrides :not(.is-form-suggest) by source order");
  ok(css.indexOf(rightSingle) > css.indexOf(rightBase) && css.indexOf(rightBase) >= 0, "right single armory cap overrides :not(.is-form-suggest) by source order");
});

test("V77-05: narrow desktop above-mascot fan fallback (all 3 styles + click fill + bounds hide) and remote mirror stale/partial tabSuggestion hydration", async t => {
  // 1) MacBook Pro narrow window + right 工作状态 aside -> above placement shows all 3 directions, fills without sending.
  let seq = 12;
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: seq, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: seq, text: "默认 Tab 提示",
          directions: [
            { tag: "推进", tone: "green", label: "继续实现", prompt: "继续实现窄窗兜底" },
            { tag: "优化", tone: "amber", label: "打磨布局", prompt: "打磨上方胶囊间距" },
            { tag: "探讨", tone: "blue", label: "检查边界", prompt: "检查极窄视口隐藏" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1440; h.window.innerHeight = 900; h.document.defaultView = h.window;
  const aside = h.document.createElement("aside");
  aside.setAttribute("aria-label", "工作状态");
  aside._rect = { width: 320, height: 900, top: 0, right: 1440, bottom: 900, left: 1120, x: 1120, y: 0 };
  h.document.body.appendChild(aside);
  const m = h.mountComposer();
  m.shell._rect = { width: 680, height: 120, top: 720, right: 1080, bottom: 840, left: 400, x: 400, y: 720 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  eq(host.style.getPropertyValue("--t3-comp-above-fan-w"), "300px", "sets clamped --t3-comp-above-fan-w");
  eq(host.style.getPropertyValue("--t3-comp-fan-max-w"), "120px", "preserves --t3-comp-fan-max-w");
  eq(fanHost.hidden, false, "narrow desktop with room above keeps fan visible");
  eq(fanHost.getAttribute("data-fan-placement"), "above", "places fan above mascot when rightAvail < 164");
  const items = fanHost.querySelectorAll(".t3-comp-fan-item");
  eq(items.length, 3, "renders all 3 directions in above mode");
  includes(fanHost.innerHTML, "继续实现", "打磨布局", "检查边界");

  // Clamped above width when mascot is closer to left edge.
  m.shell._rect = { width: 220, height: 120, top: 720, right: 260, bottom: 840, left: 40, x: 40, y: 720 };
  aside._rect = { width: 320, height: 900, top: 0, right: 620, bottom: 900, left: 300, x: 300, y: 0 };
  h.window.innerWidth = 620;
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.style.getPropertyValue("--t3-comp-above-fan-w"), "244px", "above width tracks mascotRight - 16");
  eq(fanHost.hidden, false); eq(fanHost.getAttribute("data-fan-placement"), "above");

  // Restore MBP geometry and click fills without send.
  h.window.innerWidth = 1440;
  aside._rect = { width: 320, height: 900, top: 0, right: 1440, bottom: 900, left: 1120, x: 1120, y: 0 };
  m.shell._rect = { width: 680, height: 120, top: 720, right: 1080, bottom: 840, left: 400, x: 400, y: 720 };
  h.fireWindow("resize", {}); await sleep(30);
  fanHost.dispatch("click", { target: fanHost.querySelectorAll(".t3-comp-fan-item")[1] }); await sleep(20);
  eq(m.calls.dispatch.length, 1, "above click fills composer once without send");
  eq(m.calls.dispatch[0].text, "打磨上方胶囊间距");
  eq(bubble(h).querySelector(".t3-comp-bubble"), null, "fill from above mode does not open bubble");
  eq(fanHost.hidden, true, "hides after fill");

  // New sequence re-shows fan; test boundary hides (vw < 520, top < 112) and right restore.
  seq = 13;
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  await sleep(650); await flushRpc();
  eq(fanHost.hidden, false, "fan restores on new sequence");
  m.shell._rect = { width: 680, height: 120, top: 144, right: 1080, bottom: 264, left: 400, x: 400, y: 144 }; // muse-3d hostTop = 112
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "hostTop === 112 stays visible above");
  m.shell._rect = { width: 680, height: 120, top: 143, right: 1080, bottom: 263, left: 400, x: 400, y: 143 }; // muse-3d hostTop = 111
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, true, "hostTop < 112 hides fan");
  m.shell._rect = { width: 680, height: 120, top: 720, right: 1080, bottom: 840, left: 400, x: 400, y: 720 };
  h.window.innerWidth = 519;
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, true, "vw < 520 hides fan");
  h.window.innerWidth = 1440; aside.remove();
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "removing sidebar restores fan");
  eq(fanHost.getAttribute("data-fan-placement"), "right", "rightAvail >= 164 switches back to right placement");

  // CSS contract: above overrides placed after step/ghost rules, covers muse-3d, hover left, dark & motion-off.
  const css = cssOf(h);
  const aboveHostRule = '.t3-comp-fan-host[data-fan-placement="above"]{left:auto;right:0;bottom:calc(100% + 6px)';
  const aboveMuseRule = '.t3-comp-skin-muse-3d .t3-comp-fan-host[data-fan-placement="above"]{bottom:calc(100% + 8px)}';
  const stepBaseIdx = css.indexOf('.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item[data-fan-idx="1"]');
  const ghostBaseIdx = css.indexOf('.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item{');
  const aboveStepIdx = css.indexOf('.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"]');
  const aboveGhostIdx = css.indexOf('.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"]');
  includes(css, aboveHostRule, aboveMuseRule,
    '.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-rays{display:none}',
    '.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-dismiss{left:auto;right:0}',
    "max-width:min(280px,var(--t3-comp-above-fan-w,260px))",
    "--step-x:0px;transform:translateX(0px) rotate(0deg)",
    "transform:translateX(-4px) rotate(0deg)",
    ".t3-comp-motion-off .t3-comp-fan-host[data-fan-style] .t3-comp-fan-item",
  );
  ok(aboveStepIdx > stepBaseIdx && stepBaseIdx >= 0, "above step override follows base step rule");
  ok(aboveGhostIdx > ghostBaseIdx && ghostBaseIdx >= 0, "above ghost override follows base ghost rule");
  const reduced = (css.match(/@media \(prefers-reduced-motion:reduce\)\{[\s\S]*?\}\}/g) ?? []).join("\n");
  includes(reduced, ".t3-comp-fan-host[data-fan-style] .t3-comp-fan-item");

  // 2) Cross-tunnel remote mirror hydration: stale seq replaced, followup not short-circuited, partial directions upgraded, no downgrade.
  const crypto = require("node:crypto");
  const sha = s => crypto.createHash("sha256").update(s).digest("hex");
  const makeRemote = ({ seq, threadTab, mirrorTab, captureTimers = false }) => {
    const tid = `t-v7705-${seq}`, pid = "proj-v7705", msgId = `msg-${seq}`;
    const timers = new Map();
    const rh = createHarness({ rpcHandler(a, p) {
      if (a === "companion:thread:reportRemoteProjection" || a === "companion:thread:state") {
        return { ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false, sync: { sequence: seq, state: "idle", changed: 1, blocked: 0 }, tabSuggestion: threadTab, riskAlert: null };
      }
      return defaultRpc(a, p);
    } });
    if (captureTimers) {
      rh.ctx.later = (fn, ms) => { timers.set(fn, ms); return fn; };
      rh.ctx.cancelTimer = id => timers.delete(id);
    }
    const origCr = rh.document.createElement.bind(rh.document);
    rh.document.createElement = tag => v70AttachCssVarStyle(origCr(tag));
    rh.window.innerWidth = 1440; rh.window.innerHeight = 900; rh.document.defaultView = rh.window;
    rh.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
      environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/srv/proj-v7705" } : null;
    rh.window.__t3HudRemoteRpc = async (_e, tag, payload) => {
      if (tag === "projects.readFile" && String(payload.relativePath || "").startsWith(".t3-hub/companion/threads/")) {
        return mirrorTab ? { ok: true, value: { contents: JSON.stringify({
          schemaVersion: 1, projectId: pid, threadId: tid, blocked: false, anchorMessageIdHash: sha(msgId),
          tabSuggestion: mirrorTab,
        }) } } : { ok: true, value: { contents: "" } };
      }
      return { ok: true, value: { contents: "" } };
    };
    v63BindRoute(rh, tid);
    v63MountFiber(rh, {
      thread: { id: tid, projectId: pid, worktreePath: null },
      messages: [{ id: msgId, role: "assistant", text: "done", createdAt: { epochMilliseconds: 1700000003000 } }],
      runs: [{ status: "completed" }], runtimeRequests: [], full: true,
    });
    const rm = rh.mountComposer();
    const raside = rh.document.createElement("aside");
    raside._rect = { width: 320, height: 900, top: 0, right: 1440, bottom: 900, left: 1120, x: 1120, y: 0 };
    rh.document.body.appendChild(raside);
    rm.shell._rect = { width: 680, height: 120, top: 720, right: 1080, bottom: 840, left: 400, x: 400, y: 720 };
    return { rh, timers };
  };

  // 2a) Stale tabSuggestion (seq 4 vs sync seq 5) does not block remote mirror replacement (3 dirs) in above mode.
  const rStale = makeRemote({
    seq: 5,
    threadTab: { sequence: 4, text: "过期旧建议", directions: [{ tag: "旧", tone: "blue", label: "过期方向", prompt: "过期" }] },
    mirrorTab: { text: "远端新建议", directions: [
      { tag: "推进", tone: "green", label: "新方向一", prompt: "执行新方向一" },
      { tag: "优化", tone: "amber", label: "新方向二", prompt: "执行新方向二" },
      { tag: "探讨", tone: "blue", label: "新方向三", prompt: "执行新方向三" },
    ] },
  });
  rStale.rh.instance = await mountPlugin(rStale.rh); t.after(() => rStale.rh.instance.dispose());
  await flushRpc(); await sleep(40);
  const rsFan = rStale.rh.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(rsFan.hidden, false, "stale tabSuggestion replaced by remote mirror");
  eq(rsFan.getAttribute("data-fan-placement"), "above");
  eq(rsFan.querySelectorAll(".t3-comp-fan-item").length, 3);
  includes(rsFan.innerHTML, "新方向一", "新方向二", "新方向三");
  excludes(rsFan.innerHTML, "过期方向");

  // 2b) Stale tabSuggestion (seq 4 vs sync seq 5) with empty mirror must still schedule remote followups.
  const rPoll = makeRemote({
    seq: 5,
    threadTab: { sequence: 4, text: "过期旧建议", directions: [{ tag: "旧", tone: "blue", label: "过期方向", prompt: "过期" }] },
    mirrorTab: null,
    captureTimers: true,
  });
  rPoll.rh.instance = await mountPlugin(rPoll.rh); t.after(() => rPoll.rh.instance.dispose());
  await flushRpc();
  const expectedDelays = [2000, 5000, 10000, 18000, 28000];
  deep([...rPoll.timers.values()].filter(ms => expectedDelays.includes(ms)).sort((a, b) => a - b), expectedDelays, "stale tabSuggestion must not short-circuit remote followup polling");

  // 2c) Same sequence with 1 direction & empty text upgrades to mirror's 3 directions and fills text.
  const rUp = makeRemote({
    seq: 6,
    threadTab: { sequence: 6, text: "", directions: [{ tag: "推进", tone: "green", label: "旧一条", prompt: "旧一条" }] },
    mirrorTab: { text: "远端补齐Tab", directions: [
      { tag: "推进", tone: "green", label: "补齐一", prompt: "执行补齐一" },
      { tag: "优化", tone: "amber", label: "补齐二", prompt: "执行补齐二" },
      { tag: "探讨", tone: "blue", label: "补齐三", prompt: "执行补齐三" },
    ] },
  });
  rUp.rh.instance = await mountPlugin(rUp.rh); t.after(() => rUp.rh.instance.dispose());
  await flushRpc(); await sleep(40);
  const ruFan = rUp.rh.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(ruFan.hidden, false);
  eq(ruFan.querySelectorAll(".t3-comp-fan-item").length, 3, "partial directions upgraded 1->3 from mirror");
  includes(ruFan.innerHTML, "补齐一", "补齐二", "补齐三");
  includes(ghostAt(rUp.rh)?.textContent ?? "", "远端补齐Tab");

  // 2d) Same sequence already holding 3 directions is not downgraded by mirror's 2 directions.
  const rKeep = makeRemote({
    seq: 7,
    threadTab: { sequence: 7, text: "已有Tab", directions: [
      { tag: "推进", tone: "green", label: "保留一", prompt: "保留一" },
      { tag: "优化", tone: "amber", label: "保留二", prompt: "保留二" },
      { tag: "探讨", tone: "blue", label: "保留三", prompt: "保留三" },
    ] },
    mirrorTab: { text: "较短镜像", directions: [
      { tag: "推进", tone: "green", label: "较短一", prompt: "较短一" },
      { tag: "优化", tone: "amber", label: "较短二", prompt: "较短二" },
    ] },
  });
  rKeep.rh.instance = await mountPlugin(rKeep.rh); t.after(() => rKeep.rh.instance.dispose());
  await flushRpc(); await sleep(40);
  const rkFan = rKeep.rh.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(rkFan.querySelectorAll(".t3-comp-fan-item").length, 3, "does not downgrade 3->2 from mirror");
  includes(rkFan.innerHTML, "保留一", "保留二", "保留三");

  // 2e) Same sequence with 3 directions upgrades to mirror's 4 directions (4th defaults to 土豆姐/purple).
  const rUp4 = makeRemote({
    seq: 8,
    threadTab: { sequence: 8, text: "已有Tab", directions: [
      { tag: "推进", tone: "green", label: "原一", prompt: "原一" },
      { tag: "优化", tone: "amber", label: "原二", prompt: "原二" },
      { tag: "探讨", tone: "blue", label: "原三", prompt: "原三" },
    ] },
    mirrorTab: { text: "远端补齐四条", directions: [
      { tag: "推进", tone: "green", label: "补一", prompt: "补一" },
      { tag: "优化", tone: "amber", label: "补二", prompt: "补二" },
      { tag: "探讨", tone: "blue", label: "补三", prompt: "补三" },
      { label: "补四", prompt: "补四" },
    ] },
  });
  rUp4.rh.instance = await mountPlugin(rUp4.rh); t.after(() => rUp4.rh.instance.dispose());
  await flushRpc(); await sleep(40);
  const ru4Fan = rUp4.rh.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  const ru4Items = ru4Fan.querySelectorAll(".t3-comp-fan-item");
  eq(ru4Items.length, 4, "partial directions upgraded 3->4 from mirror");
  ok(ru4Items[3].classList.contains("is-tone-purple"), "upgraded 4th item uses is-tone-purple");
  includes(ru4Items[3].innerHTML, "土豆姐", "补四");

  // 2f) Same sequence already holding 4 directions is not downgraded by mirror's 2 directions.
  const rKeep4 = makeRemote({
    seq: 9,
    threadTab: { sequence: 9, text: "已有四条Tab", directions: [
      { tag: "推进", tone: "green", label: "四一", prompt: "四一" },
      { tag: "优化", tone: "amber", label: "四二", prompt: "四二" },
      { tag: "探讨", tone: "blue", label: "四三", prompt: "四三" },
      { tag: "土豆姐", tone: "purple", label: "四四", prompt: "四四" },
    ] },
    mirrorTab: { text: "较短镜像", directions: [
      { tag: "推进", tone: "green", label: "短一", prompt: "短一" },
      { tag: "优化", tone: "amber", label: "短二", prompt: "短二" },
    ] },
  });
  rKeep4.rh.instance = await mountPlugin(rKeep4.rh); t.after(() => rKeep4.rh.instance.dispose());
  await flushRpc(); await sleep(40);
  const rk4Fan = rKeep4.rh.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-fan-host");
  eq(rk4Fan.querySelectorAll(".t3-comp-fan-item").length, 4, "does not downgrade 4->2 from mirror");
  includes(rk4Fan.innerHTML, "四一", "四二", "四三", "四四", "土豆姐");
});

test("V77-06: vertical-band obstacle detection keeps fan right/right-low around partial 工作状态 aside and falls back above on true occlusion", async t => {
  let seq = 31;
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: seq, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: seq, text: "默认 Tab 提示",
          directions: [
            { tag: "推进", tone: "green", label: "继续实现", prompt: "继续实现垂直避让" },
            { tag: "优化", tone: "amber", label: "靠右贴底", prompt: "贴近输入框右侧展开" },
            { tag: "探讨", tone: "blue", label: "验证边界", prompt: "验证低位视口退回" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1512; h.window.innerHeight = 982; h.document.defaultView = h.window;
  const aside = h.document.createElement("aside");
  aside.setAttribute("data-thread-details-panel", "inline");
  aside.setAttribute("aria-label", "工作状态");
  // 1) MacBook Pro short top-right 工作状态 card (bottom 520 < fanTop 677) leaves full right room.
  aside._rect = { width: 272, height: 464, top: 56, right: 1500, bottom: 520, left: 1228, x: 1228, y: 56 };
  h.document.body.appendChild(aside);
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 130, top: 810, right: 1116, bottom: 940, left: 380, x: 380, y: 810 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  eq(fanHost.hidden, false, "short top-right card keeps fan visible");
  eq(fanHost.getAttribute("data-fan-placement"), "right", "short top-right card keeps standard right placement");
  eq(host.style.getPropertyValue("--t3-comp-fan-max-w"), "276px", "standard right gets full 276px cap");
  eq(host.dataset.fanRightLow, undefined, "fanRightLow unset in standard right placement");
  eq(fanHost.querySelectorAll(".t3-comp-fan-item").length, 3, "renders all 3 directions");

  // 2) Taller 工作状态 card (bottom 795 overlaps [fanTop 677, fanBottom 809] but <= lowTop 806) -> right-low.
  aside._rect = { width: 272, height: 739, top: 56, right: 1500, bottom: 795, left: 1228, x: 1228, y: 56 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "partial card above composer keeps fan visible in right-low");
  eq(fanHost.getAttribute("data-fan-placement"), "right-low", "switches to right-low when low band is clear");
  eq(host.dataset.fanRightLow, "1", "sets host.dataset.fanRightLow = 1");
  eq(host.style.getPropertyValue("--t3-comp-fan-low-top"), "28px", "sets --t3-comp-fan-low-top = 28px (806 - 778)");
  eq(host.style.getPropertyValue("--t3-comp-fan-max-w"), "276px", "right-low keeps 276px max-w");
  fanHost.dispatch("click", { target: fanHost.querySelectorAll(".t3-comp-fan-item")[1] }); await sleep(20);
  eq(m.calls.dispatch.length, 1, "right-low click fills composer once without send");
  eq(m.calls.dispatch[0].text, "贴近输入框右侧展开");
  eq(bubble(h).querySelector(".t3-comp-bubble"), null, "right-low fill does not open bubble");
  eq(fanHost.hidden, true, "hides after fill");

  // Re-show fan on new sequence for occlusion and low-viewport checks.
  seq = 32;
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  await sleep(650); await flushRpc();
  eq(fanHost.hidden, false, "fan restores on new sequence");
  eq(fanHost.getAttribute("data-fan-placement"), "right-low");

  // 3) Full-height card reaching bottom 950 occludes low band -> clears right-low and falls back above.
  aside._rect = { width: 272, height: 894, top: 56, right: 1500, bottom: 950, left: 1228, x: 1228, y: 56 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.dataset.fanRightLow, undefined, "true occlusion clears fanRightLow");
  eq(host.style.getPropertyValue("--t3-comp-fan-low-top"), "", "true occlusion clears --t3-comp-fan-low-top");
  eq(fanHost.getAttribute("data-fan-placement"), "above", "true occlusion falls back above");
  eq(fanHost.hidden, false, "above fallback stays visible when room above exists");

  // 4) Low viewport height (vh=880 -> lowBottom 922 > 872) refuses right-low and falls back above.
  aside._rect = { width: 272, height: 739, top: 56, right: 1500, bottom: 795, left: 1228, x: 1228, y: 56 };
  h.window.innerHeight = 880;
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.dataset.fanRightLow, undefined, "insufficient bottom viewport clears fanRightLow");
  eq(host.style.getPropertyValue("--t3-comp-fan-low-top"), "", "insufficient bottom viewport clears --t3-comp-fan-low-top");
  eq(fanHost.getAttribute("data-fan-placement"), "above", "insufficient bottom viewport falls back above");

  // 5) CSS contract: right-low container (incl. muse-3d), hidden rays, compact stack, all 3 styles after base rules, right hover slide.
  const css = cssOf(h);
  const stepBaseIdx = css.indexOf('.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item[data-fan-idx="1"]');
  const ghostBaseIdx = css.indexOf('.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item{');
  const lowStepIdx = css.indexOf('.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"]');
  const lowGhostIdx = css.indexOf('.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"]');
  includes(css,
    '.t3-comp-fan-host[data-fan-placement="right-low"]{left:calc(100% + 12px);right:auto;top:var(--t3-comp-fan-low-top,48px);bottom:auto;align-items:flex-start}',
    '.t3-comp-skin-muse-3d .t3-comp-fan-host[data-fan-placement="right-low"]{left:calc(100% + 22px);top:var(--t3-comp-fan-low-top,28px);bottom:auto}',
    '.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-rays{display:none}',
    '.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-stack{align-items:flex-start;gap:6px;padding-top:14px}',
    '.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-dismiss{left:0;right:auto}',
    'padding:5px 10px;transform-origin:left center;--step-x:0px;transform:translateX(0px) rotate(0deg)',
    'transform:translateX(6px) rotate(0deg)',
    '.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-item',
    '.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-item',
  );
  ok(lowStepIdx > stepBaseIdx && stepBaseIdx >= 0, "right-low step override follows base step rule");
  ok(lowGhostIdx > ghostBaseIdx && ghostBaseIdx >= 0, "right-low ghost override follows base ghost rule");
});

test("V77-06b: 4-item fan dynamically expands right obstacle band, right-low height (rejecting 124px), and above minTop (rejecting 120px)", async t => {
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: 41, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: {
          sequence: 41, text: "默认 Tab 提示",
          directions: [
            { tag: "推进", tone: "green", label: "推进一", prompt: "推进提示一" },
            { tag: "优化", tone: "amber", label: "优化二", prompt: "优化提示二" },
            { tag: "探讨", tone: "blue", label: "探讨三", prompt: "探讨提示三" },
            { label: "土豆姐四", prompt: "土豆姐提示四" },
          ],
        },
      };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1512; h.window.innerHeight = 982; h.document.defaultView = h.window;
  const aside = h.document.createElement("aside");
  aside.setAttribute("data-thread-details-panel", "inline");
  aside.setAttribute("aria-label", "工作状态");
  // 1) Aside bottom 636 is outside both 3-item [677, 809] and unrotated 4-item [637, 831] bands,
  //    but overlaps idx=0's rotated (-11.5deg, 276px max-w) top tip at ~609.5 inside [605, 831] (204px).
  aside._rect = { width: 272, height: 580, top: 56, right: 1500, bottom: 636, left: 1228, x: 1228, y: 56 };
  h.document.body.appendChild(aside);
  const m = h.mountComposer();
  m.shell._rect = { width: 736, height: 130, top: 810, right: 1116, bottom: 940, left: 380, x: 380, y: 810 };
  h.instance = await mountPlugin(h); t.after(() => h.instance.dispose());
  await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  eq(fanHost.querySelectorAll(".t3-comp-fan-item").length, 4, "renders all 4 directions incl. 土豆姐");
  eq(fanHost.hidden, false, "4-item fan avoids upper obstacle via right-low without waiting for resize");
  eq(fanHost.getAttribute("data-fan-placement"), "right-low", "detects obstacle overlapping rotated idx=0 top tip (bottom=636 inside 204px band)");
  eq(host.dataset.fanRightLow, "1", "sets fanRightLow=1 for 4-item avoidance");

  // 2) right-low has only 124px left (vh=938 -> vh-8=930, lowTop=806 -> 124px < 150px) -> refuse right-low and fall back above.
  aside._rect = { width: 272, height: 739, top: 56, right: 1500, bottom: 795, left: 1228, x: 1228, y: 56 };
  h.window.innerHeight = 938;
  h.fireWindow("resize", {}); await sleep(30);
  eq(host.dataset.fanRightLow, undefined, "refuses right-low when only 124px remains for 4 items");
  eq(host.style.getPropertyValue("--t3-comp-fan-low-top"), "", "clears --t3-comp-fan-low-top when 124px < 150px");
  eq(fanHost.getAttribute("data-fan-placement"), "above", "falls back above instead of clipping 4th item in right-low");
  eq(fanHost.hidden, false, "above fallback stays visible when hostTop=778 >= 152");

  // 3) above has only 120px left (shell top=152 -> muse-3d hostTop=120 < 152) -> must not expand above.
  h.window.innerHeight = 982;
  aside._rect = { width: 272, height: 894, top: 56, right: 1500, bottom: 950, left: 1228, x: 1228, y: 56 };
  m.shell._rect = { width: 736, height: 130, top: 152, right: 1116, bottom: 282, left: 380, x: 380, y: 152 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, true, "hides 4-item fan when above room is only 120px (< 152px)");

  // Exact boundary check: shell top=184 -> hostTop=152 -> visible above.
  m.shell._rect = { width: 736, height: 130, top: 184, right: 1116, bottom: 314, left: 380, x: 380, y: 184 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "shows 4-item fan above at exact hostTop=152 boundary");
  eq(fanHost.getAttribute("data-fan-placement"), "above");

  // 4) No right obstacle, but composer near viewport top (shell top=184 -> fanBottom=183 < 204):
  //    must not open "right" (would clip rotated idx=0 above viewport top), falls back to "right-low".
  aside._rect = { width: 0, height: 0, top: 0, right: 0, bottom: 0, left: 2000, x: 2000, y: 0 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false, "4-item fan stays visible via right-low when top viewport room < 204px");
  eq(fanHost.getAttribute("data-fan-placement"), "right-low", "refuses right placement when fanBottom=183 < 204px");

  // Exact top-clearance boundary: shell top=205 -> hostTop=173, fanBottom=204 >= 204 -> opens "right".
  m.shell._rect = { width: 736, height: 130, top: 205, right: 1116, bottom: 335, left: 380, x: 380, y: 205 };
  h.fireWindow("resize", {}); await sleep(30);
  eq(fanHost.hidden, false);
  eq(fanHost.getAttribute("data-fan-placement"), "right", "opens right once fanBottom reaches 204px top clearance");
});

test("V77-07: stale riskAlert from older turn auto-unlocks new-turn Tab ghost and 3 directions locally and cross-tunnel while preserving current-turn guard", async t => {
  const dirs = prefix => [
    { tag: "推进", tone: "green", label: `${prefix}一`, prompt: `${prefix}提示一` },
    { tag: "优化", tone: "amber", label: `${prefix}二`, prompt: `${prefix}提示二` },
    { tag: "探讨", tone: "blue", label: `${prefix}三`, prompt: `${prefix}提示三` },
  ];
  const makeAlert = (sequence, fingerprint, boundarySummary, question, optB = "方案 B") => ({
    sequence, fingerprint, boundarySummary, question, createdAtMs: 1700000000000 + sequence,
    options: [
      { id: "opt-a", label: "继续处理", recommended: true },
      { id: "opt-b", label: optB },
    ],
  });
  const assertNoAskBadge = host => {
    const askBadge = host.querySelector(".t3-comp-mascot-badge.is-ask");
    ok(!askBadge || askBadge.hidden === true, "no visible purple ? badge for stale riskAlert");
    excludes(host.innerHTML, "#7c3aed");
  };

  // 1) Local stale riskAlert (7368092 < 7375281) must auto-unlock current turn Tab ghost & 4 directions (incl. 土豆姐/purple).
  let localSeq = 7375281;
  let localTab = { sequence: 7375281, text: "本轮全新 Tab 建议", directions: [...dirs("本轮方向"), { label: "本轮土豆姐", prompt: "本轮土豆姐提示" }] };
  let localRisk = makeAlert(7368092, "fp-stale-7368092", "旧轮次遗留边界", "旧轮次遗留拍板？");
  const h = createHarness({ rpcHandler(a, p) {
    if (a === "companion:thread:state") {
      return {
        ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
        sync: { sequence: localSeq, state: "idle", changed: 1, blocked: 0 },
        tabSuggestion: localTab, riskAlert: localRisk,
      };
    }
    if (a === "companion:wiki:get") return phase2Wiki();
    if (a === "companion:wiki:compile") {
      return { ...phase2Wiki(), compiledByLlm: true, riskAlert: makeAlert(5, "fp-compile-stale-5", "编译慢回旧边界", "第五轮风险拍板？", "旧方案 B") };
    }
    return defaultRpc(a, p);
  } });
  const origCreate = h.document.createElement.bind(h.document);
  h.document.createElement = tag => v70AttachCssVarStyle(origCreate(tag));
  h.window.innerWidth = 1920; h.window.innerHeight = 1024; h.document.defaultView = h.window;
  const m = h.mountComposer();
  m.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
  h.instance = await mountPlugin(h);
  t.after(() => { h.instance.dispose(); m.shell.remove(); });
  h.fireWindow("resize", {}); await flushRpc(); await sleep(30);

  const host = h.document.getElementById("t3-comp-mascot-host");
  const fanHost = host.querySelector(".t3-comp-fan-host");
  includes(ghostAt(h)?.textContent ?? "", "本轮全新 Tab 建议");
  eq(fanHost.hidden, false, "new-turn fan directions visible despite stale riskAlert");
  const localItems = fanHost.querySelectorAll(".t3-comp-fan-item");
  eq(localItems.length, 4, "stale riskAlert unlocks all 4 directions incl. 土豆姐");
  ok(localItems[3].classList.contains("is-tone-purple"), "4th unlocked item has is-tone-purple");
  includes(fanHost.innerHTML, "本轮方向一", "本轮方向二", "本轮方向三", "土豆姐", "本轮土豆姐");
  excludes(fanHost.innerHTML, "推荐", "方案 B");
  excludes(bubble(h).innerHTML, "旧轮次遗留边界", "旧轮次遗留拍板？", "discussion-submit");
  assertNoAskBadge(host);

  // 2) Same session switches to current-turn riskAlert (seq 5 == 5) -> guard still fires;
  //    advancing to seq 6 with lingering riskAlert seq 5 auto-unlocks round 6 (and stale compile alert is ignored).
  localSeq = 5;
  localTab = { sequence: 5, text: "第五轮被屏蔽建议", directions: dirs("第五轮方向") };
  localRisk = makeAlert(5, "fp-turn-5", "第五轮当轮边界", "第五轮风险拍板？", "旧方案 B");
  click(h, "refresh"); await sleep(35);
  includes(bubble(h).innerHTML, "第五轮当轮边界", "第五轮风险拍板？", "discussion-submit");
  eq(ghostAt(h)?.textContent?.trim() ?? "", "", "current-turn riskAlert still blocks Tab ghost");

  localSeq = 6;
  localTab = { sequence: 6, text: "第六轮全新 Tab 建议", directions: dirs("第六轮方向") };
  // Intentionally leave localRisk at sequence 5.
  click(h, "refresh"); await sleep(35);
  excludes(bubble(h).innerHTML, "第五轮当轮边界", "第五轮风险拍板？", "discussion-submit");
  includes(ghostAt(h)?.textContent ?? "", "第六轮全新 Tab 建议");
  assertNoAskBadge(host);
  // bubble-flow leaves an already-open bubble visible until closed; fan yields while visible (per V72-02).
  bubbleAction(h, "close"); await sleep(20);
  eq(fanHost.hidden, false, "round 6 unlocks fan directions over lingering round 5 riskAlert");
  includes(fanHost.innerHTML, "第六轮方向一", "第六轮方向二", "第六轮方向三");
  excludes(fanHost.innerHTML, "方案 B", "旧方案 B");
  assertNoAskBadge(host);

  // Slow compile returning round 5 riskAlert during round 6 must not reinstate the stale risk popup.
  openBubble(h); bubbleAction(h, "view-steward"); bubbleAction(h, "wiki-mode-wiki"); await flushRpc();
  bubbleAction(h, "wiki-compile-now"); await flushRpc();
  excludes(bubble(h).innerHTML, "编译慢回旧边界", "第五轮风险拍板？", "discussion-submit");
  bubbleAction(h, "close"); await sleep(20);
  includes(ghostAt(h)?.textContent ?? "", "第六轮全新 Tab 建议");
  assertNoAskBadge(host);

  // 3) Cross-tunnel mirror: host tabSuggestion seq 7375281 beats host riskAlert seq 7368092 despite different remote sync seq domain.
  const makeMirrorHarness = ({ tid, pid, msgId, anchorId, remoteSyncSeq, mirrorTab, mirrorRisk, mirrorSyncSeq, remoteTab = null, remoteSyncState = "idle", messages, runs, mirrorGate }) => {
    const key = v63MirrorKeyRef(tid);
    const stateRef = { syncSeq: remoteSyncSeq, syncState: remoteSyncState, tab: remoteTab, mirrorTab, mirrorRisk, mirrorSyncSeq, anchorId, gate: mirrorGate };
    const rh = createHarness({ rpcHandler(a, p) {
      if (a.endsWith("thread:reportRemoteProjection") || a.endsWith("thread:state")) {
        return {
          ...defaultRpc(a, p), supervising: true, supervisionLevel: "l1", muted: false,
          sync: { sequence: stateRef.syncSeq, state: stateRef.syncState, changed: 1, blocked: 0 },
          tabSuggestion: stateRef.tab, riskAlert: null,
        };
      }
      if (a.endsWith("chat:history")) return { ok: true, turns: [] };
      if (a.endsWith("ledger:list")) return { ok: true, revision: 1, claims: [] };
      return defaultRpc(a, p);
    } });
    const rc = rh.document.createElement.bind(rh.document);
    rh.document.createElement = tag => v70AttachCssVarStyle(rc(tag));
    rh.window.innerWidth = 1920; rh.window.innerHeight = 1024; rh.document.defaultView = rh.window;
    rh.window.__t3HudRemoteProject = ({ environmentId, threadId }) =>
      environmentId === v63RemoteEnv && threadId === tid ? { environmentId, threadId, projectRoot: "/Users/host/repo" } : null;
    rh.window.__t3HudRemoteRpc = async (_envId, _tag, payload) => {
      if (stateRef.gate) await stateRef.gate.promise;
      if (payload.relativePath === ".t3-hub/companion/project.json") return v63MirrorRes({ schemaVersion: 1, projectId: pid });
      if (payload.relativePath === `.t3-hub/companion/threads/${key}.json`) {
        return v63MirrorRes({
          schemaVersion: 1, projectId: pid, threadId: tid, blocked: false,
          ...(stateRef.mirrorSyncSeq !== undefined ? { syncSequence: stateRef.mirrorSyncSeq } : {}),
          anchorMessageIdHash: stateRef.anchorId ? v63MirrorSha256(stateRef.anchorId) : "",
          tabSuggestion: stateRef.mirrorTab, riskAlert: stateRef.mirrorRisk,
        });
      }
      return { ok: true, value: { contents: "" } };
    };
    const setFiber = (nextMessages, nextRuns = [{ status: "completed" }]) => {
      v63MountFiber(rh, { thread: { id: tid, projectId: pid, worktreePath: null }, messages: nextMessages, runs: nextRuns, full: true });
    };
    v63BindRoute(rh, tid);
    setFiber(messages ?? [{ id: msgId, role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } }], runs);
    const rm = rh.mountComposer();
    rm.shell._rect = { width: 700, height: 120, top: 820, right: 1200, bottom: 940, left: 500, x: 500, y: 820 };
    return { rh, rm, stateRef, setFiber };
  };

  const c = makeMirrorHarness({
    tid: "thread:v7707:mirror-stale", pid: "proj-v7707-c", msgId: "msg-v7707-c", anchorId: "msg-v7707-c",
    remoteSyncSeq: 10,
    mirrorTab: { sequence: 7375281, text: "跨隧道新 Tab", directions: dirs("跨隧道方向") },
    mirrorRisk: makeAlert(7368092, "fp-remote-stale", "跨隧道旧边界", "跨隧道旧风险问题？", "旧选项B"),
  });
  c.rh.instance = await mountPlugin(c.rh);
  t.after(() => { c.rh.instance.dispose(); c.rm.shell.remove(); });
  c.rh.fireWindow("resize", {}); await flushRpc(); await sleep(40);
  const cHost = c.rh.document.getElementById("t3-comp-mascot-host");
  const cFan = cHost.querySelector(".t3-comp-fan-host");
  excludes(bubble(c.rh).innerHTML, "跨隧道旧边界", "跨隧道旧风险问题？", "discussion-submit");
  includes(ghostAt(c.rh)?.textContent ?? "", "跨隧道新 Tab");
  eq(cFan.hidden, false, "remote mirror stale riskAlert unlocks 3 fan directions");
  eq(cFan.querySelectorAll(".t3-comp-fan-item").length, 3);
  includes(cFan.innerHTML, "跨隧道方向一", "跨隧道方向二", "跨隧道方向三");
  excludes(cFan.innerHTML, "旧选项B", "推荐");
  assertNoAskBadge(cHost);

  // 4) Cross-tunnel mirror whose anchor hash does not match latest assistant message drops stale riskAlert.
  const d = makeMirrorHarness({
    tid: "thread:v7707:mirror-anchor", pid: "proj-v7707-d", msgId: "msg-new-reply", anchorId: "msg-old-reply",
    remoteSyncSeq: 12,
    mirrorTab: { text: "锚点过期 Tab", directions: dirs("过期方向") },
    mirrorRisk: makeAlert(99, "fp-anchor-stale", "锚点过期边界", "锚点过期风险？", "旧选项B"),
  });
  d.rh.instance = await mountPlugin(d.rh);
  t.after(() => { d.rh.instance.dispose(); d.rm.shell.remove(); });
  d.rh.fireWindow("resize", {}); await flushRpc(); await sleep(40);
  const dHost = d.rh.document.getElementById("t3-comp-mascot-host");
  excludes(bubble(d.rh).innerHTML, "锚点过期边界", "锚点过期风险？", "discussion-submit");
  eq(ghostAt(d.rh)?.textContent?.trim() ?? "", "", "mismatched anchor also keeps stale Tab suggestion hidden");
  assertNoAskBadge(dHost);

  // 5) BLOCK #1: mirror with tabSuggestion:null + syncSequence:90 filters stale riskAlert seq 80, keeping remote Tab & 3 dirs.
  const e = makeMirrorHarness({
    tid: "thread:v7707:mirror-syncseq", pid: "proj-v7707-e", msgId: "msg-a-n1", anchorId: "msg-a-n1",
    remoteSyncSeq: 14,
    remoteTab: { sequence: 14, text: "远端预热 Tab", directions: dirs("远端方向") },
    mirrorSyncSeq: 90,
    mirrorTab: null,
    mirrorRisk: makeAlert(80, "fp-syncseq-stale", "syncSeq旧边界", "syncSeq旧风险？", "旧选项B"),
  });
  e.rh.instance = await mountPlugin(e.rh);
  t.after(() => { e.rh.instance.dispose(); e.rm.shell.remove(); });
  e.rh.fireWindow("resize", {}); await flushRpc(); await sleep(40);
  const eHost = e.rh.document.getElementById("t3-comp-mascot-host");
  const eFan = eHost.querySelector(".t3-comp-fan-host");
  excludes(bubble(e.rh).innerHTML, "syncSeq旧边界", "syncSeq旧风险？", "discussion-submit");
  includes(ghostAt(e.rh)?.textContent ?? "", "远端预热 Tab");
  eq(eFan.hidden, false, "remote prewarmed 3 directions stay visible when mirror syncSequence > riskAlert.sequence");
  includes(eFan.innerHTML, "远端方向一", "远端方向二", "远端方向三");
  excludes(eFan.innerHTML, "旧选项B", "推荐");
  assertNoAskBadge(eHost);

  // 6) BLOCK #2: new user message / streaming assistant / interrupted turn (lastFinishedAssistantMessageId === "") clears old riskAlert immediately.
  const f = makeMirrorHarness({
    tid: "thread:v7707:mirror-empty-anchor", pid: "proj-v7707-f", msgId: "msg-a-n", anchorId: "msg-a-n",
    remoteSyncSeq: 20,
    mirrorSyncSeq: 20,
    mirrorTab: null,
    mirrorRisk: makeAlert(20, "fp-active-20", "第N轮有效边界", "第N轮风险拍板？", "暂缓"),
  });
  f.rh.instance = await mountPlugin(f.rh);
  t.after(() => { f.rh.instance.dispose(); f.rm.shell.remove(); });
  f.rh.fireWindow("resize", {}); await flushRpc(); await sleep(40);
  const fHost = f.rh.document.getElementById("t3-comp-mascot-host");
  includes(bubble(f.rh).innerHTML, "第N轮有效边界", "第N轮风险拍板？", "discussion-submit");

  // 6a) Same remoteSyncSeq transitions to running with delayed mirror -> keepRisk must drop old riskAlert immediately before mirror settles.
  const gate = deferred();
  f.stateRef.gate = gate;
  f.stateRef.syncState = "running";
  f.setFiber([
    { id: "msg-a-n", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } },
    { id: "msg-u-n1", role: "user", text: "继续下一步", createdAt: { epochMilliseconds: 1797775205000 } },
  ], [{ status: "running" }]);
  click(f.rh, "refresh"); await sleep(25);
  excludes(bubble(f.rh).innerHTML, "第N轮有效边界", "第N轮风险拍板？", "discussion-submit");
  assertNoAskBadge(fHost);
  f.stateRef.gate = null; gate.resolve(); await sleep(35);
  excludes(bubble(f.rh).innerHTML, "第N轮有效边界", "第N轮风险拍板？", "discussion-submit");
  assertNoAskBadge(fHost);

  // 6b) Streaming assistant message (lastFinishedAssistantMessageId === "") -> stale mirror riskAlert stays blocked.
  f.stateRef.syncState = "idle";
  f.setFiber([
    { id: "msg-a-n", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } },
    { id: "msg-a-n1-stream", role: "assistant", text: "生成中", streaming: true, createdAt: { epochMilliseconds: 1797775206000 } },
  ], [{ status: "running" }]);
  click(f.rh, "refresh"); await sleep(35);
  excludes(bubble(f.rh).innerHTML, "第N轮有效边界", "第N轮风险拍板？", "discussion-submit");
  assertNoAskBadge(fHost);

  // 6c) Interrupted turn ending on user message with idle sync state -> stale mirror riskAlert stays blocked.
  f.setFiber([
    { id: "msg-a-n", role: "assistant", text: "完成", createdAt: { epochMilliseconds: 1797775204690 } },
    { id: "msg-u-n2", role: "user", text: "已中断的新问题", createdAt: { epochMilliseconds: 1797775207000 } },
  ], [{ status: "interrupted" }]);
  click(f.rh, "refresh"); await sleep(35);
  excludes(bubble(f.rh).innerHTML, "第N轮有效边界", "第N轮风险拍板？", "discussion-submit");
  assertNoAskBadge(fHost);
});

test("Phase 1 health keeps 31 companion files, line budgets and safe rendering", () => {
  for (const [dir, cap] of [["companion", 500], ["wiki-viz", 450]]) {
    const root = path.join(REPO, "hud-ui/src", dir);
    const files = fs.readdirSync(root).filter(f => f.endsWith(".ts"));
    if (dir === "companion") eq(files.length, 31);
    else for (const f of ["health-client.ts", "health-panel.ts", "health-types.ts"]) ok(files.includes(f));
    for (const f of files) {
      const src = fs.readFileSync(path.join(root, f), "utf8");
      ok(src.split("\n").length <= cap, f);
      assert.doesNotMatch(src, /\bas\s+any\b|\bas\s+unknown\s+as\b|@ts-ignore|\beval\s*\(|new\s+Function\s*\(|document\.write\s*\(|\binsertAdjacentHTML\b|<[^>]*\sonclick\s*=/i);
    }
  }
});

async function healthHarness(t, override) {
  const h = createHarness({ rpcHandler(a, p) {
    const result = override?.(a, p);
    if (result !== undefined) return result;
    switch (a) {
      case "companion:strategy:get": return { ...defaultRpc(a,p), items: [{ id: "rule1", text: "独立规则", kind: "redline", source: "legacy_confirmed" }] };
      case "companion:memory:promoteRule": return { ok: true, recordId: "r", vaultTier: "candidate" };
      case "codegraph:refresh":
      case "codegraph:health": return { ok: true, indexed: true, status: { fileCount: 77, symbolCount: 333 }, bloat: {
        oversizedFiles: [{ relPath: "big<img>.ts", lineCount: 710 }], moduleCycles: [{ modules: ["A", "B"] }],
        oversizedFunctions: [{ relPath: "f.ts", qualifiedName: "fn", lineStart: 3, lineSpan: 400 }] } };
      case "companion:dream:status": return { ok: true, state: { autoEnabled: false, lastMergedCount: 4, lastConflictsQueued: 1 } };
      case "companion:dream:conflicts": return { ok: true, conflicts: [{ id: "c", existingTitle: "<old>", proposedTitle: "<new>", conflictReason: "<reason>" }] };
      case "memory:defects": return { ok: true, defects: [{ id: "d", title: "<script>bad</script>", releaseBlocker: true, severity: "P0" }] };
      case "memory:candidateReview": return { ok: true, items: [{ id: "p", title: "<proposal>", subsystem: "candidate-scope" }] };
      case "memory:driftScan": return { ok: true, driftedCount: 9, items: [{ title: "漂移", missingPaths: ["<path>"], staleSymbols: ["<symbol>"] }] };
      default: return a.startsWith("companion:dream:") ? { ok: true } : defaultRpc(a, p);
    }
  }});
  const m = h.mountComposer();
  h.window.innerWidth = 1440; h.window.innerHeight = 900;
  h.instance = await mountPlugin(h);
  t.after(() => h.instance.dispose());
  openBubble(h);
  const click = (action, attr, value) => {
    const target = bubble(h).querySelectorAll(`[data-bubble-action="${action}"]`).find(el => !attr || el.getAttribute(attr) === value);
    ok(target, action);
    bubble(h).dispatch("click", { target });
  };
  const nav = page => click("nav-page", "data-page", page);
  const html = () => bubble(h).querySelector(".t3-comp-page-slot").innerHTML;
  return { h, m, click, nav, html };
}

test("Phase 1 loop escapes all health tabs and dispatches scoped decisions", async t => {
  const { h, click, nav, html } = await healthHarness(t);
  nav("loop"); await sleep();
  includes(html(), "已同步", "big&lt;img&gt;.ts", "上次合并 4 · 冲突 1", "&lt;script&gt;bad", "锚点漂移 (9)");
  excludes(html(), "<script>bad", "big<img>");
  click("wv-health-defect-mark", "data-value", "fixed"); await sleep();
  ok(h.calls.some(c => c.action === "memory:defects" && c.payload.id === "d" && c.payload.defectState === "fixed" && c.payload.projectRoot === "/tmp/proj"));
  click("wv-health-tab", "data-tab", "conflicts");
  includes(html(), "&lt;old&gt;", "&lt;new&gt;", "&lt;reason&gt;");
  click("wv-health-conflict-resolve", "data-value", "keep_old"); await sleep();
  ok(h.calls.some(c => c.action === "companion:dream:resolve" && c.payload.scope.threadId === "t1" && c.payload.resolution === "keep_old"));
  click("wv-health-tab", "data-tab", "candidates");
  includes(html(), "&lt;proposal&gt;", "candidate-scope");
  click("wv-health-candidate-act", "data-value", "approve"); await sleep();
  ok(h.calls.some(c => c.action === "memory:candidateReview" && c.payload.action === "approve" && c.payload.id === "p"));
  click("wv-health-tab", "data-tab", "drift");
  includes(html(), "&lt;path&gt;", "&lt;symbol&gt;");
  click("wv-health-dream-toggle"); await sleep();
  ok(h.calls.some(c => c.action === "companion:dream:toggle" && c.payload.autoEnabled === true));
  click("wv-health-cg-refresh"); await sleep();
  ok(h.calls.some(c => c.action === "codegraph:health" && c.payload.projectRoot === "/tmp/proj" && c.payload.threadId === "t1" && c.payload.environmentId === "local"));
  ok(h.calls.some(c => c.action === "codegraph:refresh" && c.payload.projectRoot === "/tmp/proj" && c.payload.threadId === "t1" && c.payload.environmentId === "local"));
});

test("Phase 1 remote blocks health RPCs and ignores late local results", async t => {
  const delayed = deferred();
  const { h, nav, html } = await healthHarness(t, a => a === "codegraph:health" ? delayed.promise : undefined);
  nav("loop"); await sleep();
  h.hooks.readRemoteProjection = id => fakeRemotePayload(id);
  h.ctx.routeKey = () => "/_t3_env_/env-9/r-loop";
  switchContext(h, { ...remote, threadId: "r-loop" }, null);
  await sleep(35); ensureBubbleOpen(h);
  const start = h.calls.length;
  nav("loop");
  delayed.resolve({ ok: true, indexed: true, bloat: { oversizedFiles: [{ relPath: "private-path" }] } });
  await sleep();
  includes(html(), "远端只读"); excludes(html(), "private-path", "上次合并 4");
  for (const action of ["wv-health-cg-refresh", "wv-health-dream-run", "wv-health-dream-toggle"]) {
    eq(bubble(h).querySelector(`[data-bubble-action="${action}"]`).disabled, true);
    syntheticAction(h, action);
  }
  syntheticAction(h, "wv-health-drift-scan"); syntheticAction(h, "wv-promote-rule"); await sleep();
  eq(h.calls.slice(start).filter(c => /^(codegraph:|memory:|companion:(dream|memory):)/.test(c.action)).length, 0);
});

test("Phase 1 private rules promote only to project candidates", async t => {
  const { h, nav, click } = await healthHarness(t);
  nav("memory"); await sleep();
  click("studio-raw-memory-toggle"); await sleep();
  click("wv-promote-rule"); await sleep();
  const call = h.calls.find(c => c.action === "companion:memory:promoteRule");
  ok(call); eq(call.payload.ruleId, "rule1"); eq(call.payload.module, "constraints");
  eq(call.payload.content, "独立规则"); eq(call.payload.scope.threadId, "t1");
});

test("Phase 1 deslop and defect drafts only fill the composer", async t => {
  const { h, m, nav, click } = await healthHarness(t);
  nav("loop"); await sleep();
  const start = h.calls.length;
  click("wv-health-deslop-fill"); await sleep();
  includes(m.calls.dispatch.at(-1).text, "/deslop", "big<img>.ts", "A → B");
  click("wv-health-defect-fill"); await sleep();
  includes(m.calls.dispatch.at(-1).text, "修复上线欠债", "(d)");
  eq(h.calls.slice(start).filter(c => /:ask|:send|:analyze/.test(c.action)).length, 0);
});
