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
const { ROUTE, SETTINGS, MODELS, CLAIM_EVIL, defaultRpc, makeHarness, scopedCallsAfter, fakeRemotePayload } = require("../hud-ui/src/companion/contract-fixtures.ts");
const createHarness = opts => makeHarness(dom, sandbox => vm.runInNewContext(uiSource, sandbox, {filename:"ui.js"}), opts);

async function mountPlugin(h) {
  assert.equal(typeof h.pendingFactory, "function", "plugin should self-register into __t3HubPendingPlugins");
  const instance = h.pendingFactory(h.ctx); await sleep(20); return instance;
}

const deferred = () => Promise.withResolvers();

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
  includes(bubble(h).innerHTML,"&lt;img","一键填入"); excludes(bubble(h).innerHTML,"<img src=x onerror");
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
  excludes(el.innerHTML,"A线程草稿","A要忘的词"); click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"一键填入");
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
const candidate=(sequence,state="candidate_done")=>({supervising:true,sync:{sequence,state,changed:1,blocked:0},analyzedThrough:5,revision:3,rounds:0,muted:false});
test("P1-09: L1 auto-supervision fires automatic analyze once per sequence (draft only)", async () => {
  let seq=10, count=0;
  const h=createHarness({rpcHandler:(a,p)=>{
    if(a.endsWith("thread:state")) return candidate(seq);
    if(a.endsWith(":analyze")) count++;
    return defaultRpc(a,p);
  }});
  const composer=h.mountComposer(); await mountPlugin(h);
  deep(rpcCalls(h,"analyze").map(p=>[p.automatic,p.mode]),[[true,"verdict"]]);
  includes(bubble(h).innerHTML,"一键填入"); eq(composer.calls.dispatch.length,0);
  click(h,"refresh"); await sleep(); eq(rpcCalls(h,"analyze").length,1); seq++;
  for(const isRunning of [true,false]) h.fireWindow("t3-hud-task-runtime",{taskRuntime:{isRunning}});
  await sleep(800); eq(rpcCalls(h,"analyze").length,2); eq(count,2);
});
test("P1-09: waiting_user auto-supervision uses translate_question; muted/supervising-off stay silent", async () => {
  for(const state of [candidate(8,"waiting_user"),{...candidate(8),muted:true},{...candidate(8),supervising:false}]) {
    const h=await mounted((a,p)=>a.endsWith("thread:state")?state:defaultRpc(a,p));
    deep(rpcCalls(h,"analyze").map(p=>[p.automatic,p.mode]),state.muted||!state.supervising?[]:[[true,"translate_question"]]);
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
test("NOTE-2: complete verdict clears the previous missing-items bubble draft", async () => {
  let count=0;
  const h=await mounted((a,p)=>a.endsWith(":analyze") && ++count===2 ?
    {analysis:{type:"Final",verdict:"complete",text:"达标了",refs:[],primary_action:null},revision:3,rounds:1}:defaultRpc(a,p));
  click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"一键填入");
  click(h,"analyze"); await sleep(); eq(bubble(h).innerHTML,"");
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
test("R3 P1-09 B candidate not blocked by same sequence pending in A",async()=>{
  const gate=deferred();
  const h=createHarness({rpcHandler:(a,p)=>a.endsWith("thread:state") ? {supervising:true,sync:{sequence:5,state:"candidate_done"}} :
    a.endsWith("analyze") && p.threadId==="t1" ? gate.promise : defaultRpc(a,p)});
  await mountPlugin(h); switchContext(h,{threadId:"t2",ok:true}); await sleep();
  assert.deepEqual(rpcCalls(h,"analyze").map(p=>[p.threadId,p.automatic]),[["t1",true],["t2",true]]);
  gate.resolve({});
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
