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
const candidate=(sequence,state="candidate_done")=>({supervising:true,sync:{sequence,state,changed:1,blocked:0},analyzedThrough:5,revision:3,rounds:0,muted:false,lastMessageAtMs:Date.now()});
test("P1-09: L1 auto-supervision fires automatic analyze once per sequence (draft only)", async () => {
  let seq=10, count=0;
  const h=createHarness({rpcHandler:(a,p)=>{
    if(a.endsWith("thread:state")) return candidate(seq);
    if(a.endsWith(":analyze")) count++;
    return defaultRpc(a,p);
  }});
  const composer=h.mountComposer(); await mountPlugin(h);
  deep(rpcCalls(h,"analyze").map(p=>[p.automatic,p.mode]),[[true,"director"]]);
  includes(bubble(h).innerHTML,"一键填入"); eq(composer.calls.dispatch.length,0);
  click(h,"refresh"); await sleep(); eq(rpcCalls(h,"analyze").length,1); seq++;
  for(const isRunning of [true,false]) h.fireWindow("t3-hud-task-runtime",{taskRuntime:{isRunning}});
  await sleep(800); eq(rpcCalls(h,"analyze").length,2); eq(count,2);
});
test("P1-09: waiting_user auto-supervision uses translate_question; muted/supervising-off stay silent", async () => {
  for(const state of [candidate(8,"waiting_user"),{...candidate(8),muted:true},{...candidate(8),supervising:false}]) {
    const h=await mounted((a,p)=>a.endsWith("thread:state")?state:!state.supervising&&a.endsWith("supervise:start")?{ok:true,supervising:false}:defaultRpc(a,p));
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
test("NOTE-2/M6: manual complete stays in bubble as 达标 card (was: clears draft); auto complete stays silent", async () => {
  let count=0;
  const h=await mounted((a,p)=>a.endsWith(":analyze") && ++count===2 ?
    {analysis:{type:"Final",verdict:"complete",text:"这一轮都做完了",refs:[],primary_action:null},revision:3,rounds:1}:defaultRpc(a,p));
  click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"一键填入");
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
test("R3 P1-09 B candidate not blocked by same sequence pending in A",async()=>{
  const gate=deferred();
  const h=createHarness({rpcHandler:(a,p)=>a.endsWith("thread:state") ? {supervising:true,sync:{sequence:5,state:"candidate_done"},analyzedThrough:0,lastMessageAtMs:Date.now()} :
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

// ---- M6: Demo bubble / micro-pill / Ask / advisor radar / handoff brief ----
const bubbleAction=(h,action)=>{const t=bubble(h).querySelector(`[data-bubble-action="${action}"]`); ok(t,"missing bubble action "+action); bubble(h).dispatch("click",{target:t});};
const openBubble=h=>{const host=h.document.getElementById("t3-comp-mascot-host"); if(h.hooks.findMainComposerShell(h.document)) host.hidden=false; const b=host.querySelector(".t3-comp-mascot-btn"); ok(b); b.dispatch("click",{target:b});};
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
  includes(bubble(h).innerHTML,"技术总监 · 随时汇报",'data-bubble-action="quick-advisor"',"🧠",'data-bubble-action="toggle-memory-book"',"📒",'data-bubble-action="toggle-quick-settings"',"⚙","○ 托管模式","稳健·成熟","高频·探索","输入你的目标，或随时问现在在干嘛…",'data-bubble-action="bubble-ask"',"发送");
  excludes(bubble(h).innerHTML,"📊 看现在进度","🔍 验收这一轮","✨ 预测下一步","💬 翻译 AI 提问","🧠 请外援梳理","帮我说清楚","问小助手","● 监工中","○ 开启监工","direct_meta_subscription","local_proxy","anthropic_direct","计费路由代码");
});
test("M6 micro-pill tones: supervising idle/complete hidden, waiting ?, missing !", async () => {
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
  mode="waiting"; click(h,"analyze"); await sleep(); eq(pill().hidden,false); eq(pill().textContent,"?"); includes(pill().className,"is-ask");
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
  setBubbleInput(h,"梳理一下缺口"); bubbleAction(h,"quick-advisor"); await sleep();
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
test("M6 Ask multi-turn history (cap 6), IME guard, thread switch clears, draft survives repaint", async () => {
  const h=await mounted((a,p)=>a.endsWith(":analyze")&&p.mode==="director"
    ? {ok:true,analysis:{type:"Final",verdict:"complete",text:"回复:"+p.text,refs:[],primary_action:null},revision:3,rounds:1} : defaultRpc(a,p));
  h.mountComposer(); openBubble(h); await sleep();
  let el=setBubbleInput(h,"第一问 <img src=x onerror=alert(1)>");
  submitBubble(h,el,{isComposing:true}); await sleep(); eq(rpcCalls(h,"analyze").length,0);
  submitBubble(h,el); await sleep();
  let call=rpcCalls(h,"analyze").at(-1); eq(call.mode,"director"); deep(plain(call.history??[]),[]);
  includes(bubble(h).innerHTML,"回复:第一问","&lt;img src=x onerror=alert(1)&gt;"); excludes(bubble(h).innerHTML,"<img src=x onerror=alert(1)>");
  el=setBubbleInput(h,"第二问"); click(h,"refresh"); await sleep();
  eq(bubbleInput(h).value,"第二问");
  submitBubble(h,bubbleInput(h)); await sleep();
  call=rpcCalls(h,"analyze").at(-1);
  deep(plain(call.history.map(t=>t.role)),["user","assistant"]); ok(call.history[1].text.includes("第一问"));
  local(h,"t2"); await sleep(); openBubble(h); await sleep();
  el=setBubbleInput(h,"新线程问题"); submitBubble(h,el); await sleep();
  deep(plain(rpcCalls(h,"analyze").at(-1).history??[]),[]);
});
test("M6 bubble rewrite stays in bubble (no openDrawer); quick-settings stay in bubble (no openSettings)", async () => {
  let drawerOpens=0, settingsOpens=0;
  const h=await mounted(); h.ctx.openDrawer=()=>{drawerOpens++;}; h.ctx.openSettings=()=>{settingsOpens++;};
  h.mountComposer(); openBubble(h); await sleep();
  input(h,"RewriteText","帮我把话说专业点"); click(h,"rewrite-submit"); await sleep();
  const rw=h.calls.filter(c=>c.action==="companion:rewrite").at(-1); ok(rw); eq(rw.payload.text,"帮我把话说专业点"); eq(drawerOpens,0);
  includes(bubble(h).innerHTML,"改写好了","一键填入");
  bubbleAction(h,"toggle-quick-settings"); await sleep();
  includes(bubble(h).innerHTML,"t3-comp-quick-settings","换 Claude 小橘人","活泼动效","自动盯进度","每20轮自动复盘项目","静音本会话","更多安全与规则设置"); eq(settingsOpens,0);
  bubble(h).dispatch("change",{target:{dataset:{bubbleSetting:"livelyMotion"},checked:false,value:"on",getAttribute() { return null; }}});
  await sleep(); eq(rpcCalls(h,"config:set").at(-1).config.livelyMotion,false);
  bubble(h).dispatch("change",{target:{dataset:{bubbleSetting:"backend"},value:"claude-code",checked:false,getAttribute() { return null; }}});
  await sleep(); const cfg=rpcCalls(h,"config:set").at(-1).config; eq(cfg.backend,"claude-code"); ok(cfg.modelId);
  bubbleAction(h,"open-settings"); await sleep(); eq(settingsOpens,1);
});
test("M6 auto advisor radar fires once per trigger, gates muted/remote; manual remote blocked in bubble", async () => {
  const hint={available:true,triggerReason:"stalled_progress",cooldownRemainingSecs:0,autoRunsUsed:0,maxAutoPerThread:20,threadTurns:5,projectTurns:12,projectSessions:3};
  const ts={...defaultRpc("companion:thread:state",{}),supervising:true,sync:{sequence:5,changed:1,blocked:0,state:"idle"},analyzedThrough:5,advisorHint:hint};
  const h=await mounted((a,p)=>a.endsWith("thread:state")?ts:defaultRpc(a,p));
  await sleep(30);
  const runs=rpcCalls(h,"advisor:run"); eq(runs.length,1); eq(runs[0].automatic,true); eq(runs[0].trigger,"stalled_progress");
  eq(microPill(h).textContent,"!"); includes(bubble(h).innerHTML,"外援深度建议");
  click(h,"refresh"); await sleep(); eq(rpcCalls(h,"advisor:run").length,1);
  for(const variant of [{...ts,muted:true},{...ts,advisorHint:null}]) {
    const hx=await mounted((a,p)=>a.endsWith("thread:state")?variant:defaultRpc(a,p)); await sleep(20);
    eq(rpcCalls(hx,"advisor:run").length,0);
  }
  const hr=await mounted(); hr.mountComposer(); openBubble(hr); await sleep();
  hr.hooks.readRemoteProjection=()=>fakeRemotePayload();
  switchContext(hr,{remote:true,environmentId:"env-9",projectId:"p1",worktreeId:"w1",threadId:"t1"}); await sleep();
  openBubble(hr); await sleep(); bubbleAction(hr,"quick-advisor"); await sleep();
  eq(rpcCalls(hr,"advisor:run").length,0); includes(bubble(hr).innerHTML,"仅本机");
});
test("M6 brief drawer: details-folded jargon, refresh/promote/dismiss/copy, promote-from-ledger, XSS escaped", async () => {
  const evilBrief={...BRIEF,confirmedRules:[{id:"rule-e",text:"别动 <script>alert(1)</script> 老数据",kind:"prohibition",polarity:"forbid"}],openGaps:[{id:"gap-e",text:"漏 <img src=x onerror=alert(1)>",kind:"gap",polarity:"allow"}]};
  const h=await mounted((a,p)=>a.endsWith("brief:get")?{ok:true,brief:evilBrief,markdown:"# 交接 <script>x</script>"}:defaultRpc(a,p));
  const el=pane(h), html=el.innerHTML;
  includes(html,"项目进度交接本","刷新交接本","一键复制交接单","&lt;script&gt;alert(1)&lt;/script&gt;","&lt;img src=x onerror=alert(1)&gt;","升进项目交接本");
  excludes(html,"<script>alert(1)</script>","<img src=x onerror=alert(1)>");
  ok(html.includes('<details class="t3-comp-details">')); ok(html.indexOf("高级状态与技术参数")<html.indexOf("同步水位"));
  click(h,"brief-refresh"); await sleep(); ok(rpcCalls(h,"brief:refresh").length>=1);
  h.actions.input({target:{name:"companionBriefRule",value:"新增长期规矩"}}); click(h,"brief-promote-text"); await sleep();
  eq(rpcCalls(h,"brief:promote").at(-1).text,"新增长期规矩");
  click(h,"brief-promote-claim","c1"); await sleep(); eq(rpcCalls(h,"brief:promote").at(-1).claimId,"c1");
  click(h,"brief-dismiss","rule-1"); await sleep(); eq(rpcCalls(h,"brief:dismiss").at(-1).id,"rule-1");
  click(h,"brief-copy"); await sleep(); ok(h.copied.some(t=>t.includes("项目交接单")));
});
test("M6 bubble handoff fills or copies markdown locally; settings advisor clamps", async () => {
  const h=await mounted(); h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h,"bubble-handoff"); await sleep();
  ok(rpcCalls(h,"brief:refresh").length>=1);
  ok(h.copied.some(t=>t.includes("项目交接单")) || bubble(h).innerHTML.includes("交接单已备好") || bubble(h).innerHTML.includes("已填入"));
  const el=pane(h,true);
  includes(el.innerHTML,"外援雷达","自动请外援");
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
  await sleep(30); eq(rpcCalls(h,"analyze").length,1); eq(bubble(h).innerHTML,""); eq(microPill(h).hidden,true); eq(microPill(h).textContent,"");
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
  bubbleAction(h2,"quick-advisor"); await sleep(20);
  bubbleAction(h2,"bubble-cancel"); await sleep();
  gate2.resolve(); await sleep(30);
  excludes(bubble(h2).innerHTML,"外援深度建议","没有跑偏，先补自测再收尾");
  eq(rpcCalls(h2,"advisor:run").length,1);
  const gate3=deferred();
  const h3=await mounted(async(a,p)=>{ if(a.endsWith("brief:refresh")) await gate3.promise; return defaultRpc(a,p); });
  const comp3=h3.mountComposer(); openBubble(h3); await sleep();
  bubbleAction(h3,"bubble-handoff"); await sleep(20);
  bubbleAction(h3,"bubble-cancel"); await sleep();
  gate3.resolve(); await sleep(30);
  eq(comp3.calls.dispatch.length,0);
  ok(!h3.copied.some(t=>t.includes("千万别动老数据")));
  excludes(bubble(h3).innerHTML,"项目交接单已备好");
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
test("M6R1 P1-02: double advisor click emits once; queued brief:refresh after cancel never reaches RPC", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{ if(a.endsWith("advisor:run")) await gate.promise; return defaultRpc(a,p); });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h,"quick-advisor"); await sleep(20);
  includes(bubble(h).innerHTML,'data-bubble-action="quick-advisor" disabled');
  eq(bubble(h).querySelector('[data-bubble-action="bubble-ask"]').disabled,true);
  eq(bubble(h).querySelector('[data-bubble-action="bubble-handoff"]').disabled,true);
  bubbleAction(h,"quick-advisor"); click(h,"analyze"); bubbleAction(h,"bubble-handoff"); await sleep();
  eq(rpcCalls(h,"advisor:run").length,1); eq(rpcCalls(h,"analyze").length,0); eq(rpcCalls(h,"brief:refresh").length,0);
  bubbleAction(h,"bubble-cancel"); await sleep(); gate.resolve(); await sleep(30);
  excludes(bubble(h).innerHTML,"外援深度建议");
  const gate2=deferred(); const gateA=deferred(); let briefCalls=0;
  const h2=await mounted(async(a,p)=>{
    if(a.endsWith("brief:refresh")){ briefCalls++; await gate2.promise; }
    if(a.endsWith(":analyze")) await gateA.promise;
    return defaultRpc(a,p);
  });
  h2.mountComposer(); openBubble(h2); await sleep();
  click(h2,"brief-refresh"); await sleep(20);
  click(h2,"brief-refresh"); await sleep(20);
  eq(briefCalls,1);
  click(h2,"analyze"); await sleep(20);
  includes(bubble(h2).innerHTML,"取消");
  bubbleAction(h2,"bubble-cancel"); await sleep();
  gate2.resolve(); gateA.resolve(); await sleep(40);
  eq(rpcCalls(h2,"brief:refresh").length,1);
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
  bubbleAction(h,"toggle-quick-settings"); await sleep();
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
  const h=await mounted();
  const comp=h.mountComposer({editorOpts:{text:"主框已有字"}});
  openBubble(h); await sleep();
  bubbleAction(h,"quick-advisor"); await sleep();
  includes(bubble(h).innerHTML,"外援深度建议","请补齐自测并说明结果");
  bubbleAction(h,"bubble-handoff"); await sleep();
  includes(bubble(h).innerHTML,"项目交接单已备好","一键填入：项目进度交接单","千万别动老数据");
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
  bubbleAction(h,"toggle-quick-settings"); await sleep();
  const mark=h.calls.length;
  bubble(h).dispatch("change",{target:{dataset:{bubbleSetting:"advisorAuto"},checked:false,value:"on",getAttribute() { return null; }}});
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
  bubbleAction(h2,"toggle-quick-settings"); await sleep();
  bubble(h2).dispatch("change",{target:{dataset:{bubbleSetting:"advisorAuto"},checked:false,value:"on",getAttribute() { return null; }}});
  await sleep(40);
  includes(pane(h2).innerHTML,"连续监工未开启");
  excludes(pane(h2).innerHTML,"L1 连续监工进行中");
});
test("M6R1 NOTE1/2/3: stale brief:get discarded, radar shows threadTurns, bubble max-height css", async () => {
  const gate=deferred();
  const newBrief={...BRIEF,confirmedRules:[{id:"rule-new",text:"新规矩生效",kind:"prohibition",polarity:"forbid"}]};
  const h=await mounted(async(a,p)=>{
    if(a.endsWith("brief:get")){ await gate.promise; return {ok:true,brief:BRIEF,markdown:"OLD_STALE_MD"}; }
    if(a.endsWith("brief:promote")) return {ok:true,brief:newBrief,markdown:"NEW_BRIEF_MD"};
    return defaultRpc(a,p);
  });
  await sleep(10);
  const el=pane(h);
  h.actions.input({target:{name:"companionBriefRule",value:"新增长期规矩"}});
  click(h,"brief-promote-text"); await sleep(30);
  includes(el.innerHTML,"NEW_BRIEF_MD");
  gate.resolve(); await sleep(40);
  includes(el.innerHTML,"NEW_BRIEF_MD");
  excludes(el.innerHTML,"OLD_STALE_MD");
  includes(cssOf(h),".t3-comp-bubble{","max-height:min(560px,calc(100vh - 140px))","display:flex;flex-direction:column",".t3-comp-bubble-scroll{overflow-y:auto;min-height:0;flex:1 1 auto}");
  const hint={available:true,triggerReason:"stalled_progress",cooldownRemainingSecs:0,autoRunsUsed:3,maxAutoPerThread:20,threadTurns:7,projectTurns:12,projectSessions:3};
  const h2=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),supervising:false,advisorHint:hint,sync:{sequence:5,changed:1,blocked:0,state:"idle"}}:defaultRpc(a,p));
  h2.mountComposer(); if (!bubble(h2).innerHTML) openBubble(h2); await sleep();
  bubbleAction(h2,"toggle-quick-settings"); await sleep();
  includes(bubble(h2).innerHTML,"本会话 7/10 轮");
  excludes(bubble(h2).innerHTML,"本会话 3/20 轮");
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
  h.mountComposer(); openBubble(h); bubbleAction(h,"toggle-quick-settings");
  const mark = h.calls.length;
  const quick = (bubbleSetting, checked) => bubble(h).dispatch("change", {
    target: { dataset: { bubbleSetting }, checked, value: "on", getAttribute() { return null; } },
  });
  quick("advisorAuto", false);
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

test("wide claude pixel badge dedup, DEADLINE_EXCEEDED copy, and three-row bubble layout", async () => {
  const h = await mounted();
  const css = cssOf(h);
  const mascotBtnRule = css.match(/\.t3-comp-mascot-btn\{([^}]*)\}/)?.[1] ?? "";
  includes(mascotBtnRule, "display:flex", "align-items:flex-end", "justify-content:center");
  const claudeSvgRule = css.match(/\.t3-comp-claude-svg\{([^}]*)\}/)?.[1] ?? "";
  includes(claudeSvgRule, "width:54px", "height:40px", "margin-bottom:12px", "overflow:visible");
  includes(css, ".t3-comp-mascot-badge{", "background:#b45309", ".t3-comp-mascot-badge.is-ask{background:#7c3aed}");
  const thinkDotRule = css.match(/\.t3-comp-lively \.t3-comp-think-dot\{([^}]*)\}/)?.[1] ?? "";
  includes(thinkDotRule, "transform-box:fill-box", "transform-origin:center");
  includes(css, "--t3-comp-link:#1d4ed8", "prefers-color-scheme:dark", "--t3-comp-link:#60a5fa");
  const linkRule = css.match(/\.t3-comp-bubble-link\{([^}]*)\}/)?.[1] ?? "";
  includes(linkRule, "var(--t3-comp-link,#1d4ed8)");
  includes(css, ".t3-comp-lively.t3-comp-state-running .t3-comp-claude-eyes", ".t3-comp-lively.t3-comp-state-verifying .t3-comp-claude-eyes");
  const formRule = css.match(/\.t3-comp-ask-form\{([^}]*)\}/)?.[1] ?? "";
  includes(formRule, "flex-direction:column");
  const bubbleInputRule = css.match(/\.t3-comp-bubble-input\{([^}]*)\}/)?.[1] ?? "";
  includes(bubbleInputRule, "width:100%");
  const askActionsRule = css.match(/\.t3-comp-ask-actions\{([^}]*)\}/)?.[1] ?? "";
  includes(askActionsRule, "justify-content:flex-end", "gap:8px");
  const footRule = css.match(/\.t3-comp-bubble-foot\{([^}]*)\}/)?.[1] ?? "";
  includes(footRule, "flex-wrap:wrap", "gap:6px 12px");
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
  includes(bubble(h).innerHTML, 'class="t3-comp-ask-actions"', 'class="t3-comp-bubble-foot"', 'class="t3-comp-bubble-ask"');
  excludes(bubble(h).innerHTML, 'class="t3-comp-ask-row"', 'class="t3-comp-ask-btns"');
  const askFormEl = bubble(h).querySelector(".t3-comp-ask-form");
  const askActionsEl = bubble(h).querySelector(".t3-comp-ask-actions");
  const footEl = bubble(h).querySelector(".t3-comp-bubble-foot");
  ok(askFormEl && askActionsEl && footEl);
  eq(askFormEl.querySelector(".t3-comp-bubble-foot"), null);
  eq(askActionsEl.querySelector(".t3-comp-bubble-foot"), null);
  eq(footEl.querySelector(".t3-comp-ask-actions"), null);
  eq(askActionsEl.querySelector('[data-bubble-action="bubble-rewrite"]'), null);
  const askBtnEl = askActionsEl.querySelector('[data-bubble-action="bubble-ask"]');
  ok(askBtnEl && askBtnEl.textContent === "发送");
  eq(inp0.getAttribute("placeholder"), "输入你的目标，或随时问现在在干嘛…");
  ok(footEl.querySelector('[data-bubble-action="bubble-handoff"]') && footEl.querySelector('[data-bubble-action="open-drawer"]'));
  setBubbleInput(h, "保持同一输入节点");
  bubbleAction(h, "toggle-quick-settings"); await sleep();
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

test("M8 control bar: toggle-autopilot + cto mode seg buttons", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep(30);
  includes(bubble(h).innerHTML, "t3-comp-control-bar", "○ 托管模式", "稳健·成熟", "高频·探索", "0/2轮");
  excludes(bubble(h).innerHTML, "t3-comp-supervise-bar", "mode-assist", "mode-autopilot", "● 监工中");
  const toggleBtn = () => bubble(h).querySelector('[data-bubble-action="toggle-autopilot"]');
  const milestoneBtn = () => bubble(h).querySelector('[data-bubble-action="cto-mode-milestone"]');
  const exploreBtn = () => bubble(h).querySelector('[data-bubble-action="cto-mode-explore"]');
  ok(toggleBtn() && !toggleBtn().className.includes("is-on"));
  ok(milestoneBtn().className.includes("is-active")); ok(!exploreBtn().className.includes("is-active"));
  bubbleAction(h, "toggle-autopilot"); await sleep(60);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === true));
  ok(rpcCalls(h, "supervise:start").length >= 1);
  ok(toggleBtn().className.includes("is-on"));
  includes(bubble(h).innerHTML, "⚡ 托管中");
  bubbleAction(h, "toggle-autopilot"); await sleep(60);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === false));
  ok(!toggleBtn().className.includes("is-on"));
  includes(bubble(h).innerHTML, "○ 托管模式");
});

test("M8 remote session forbids autopilot mode with inline error and untouched config", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  switchContext(h, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep();
  openBubble(h); await sleep();
  const before = rpcCalls(h, "config:set").filter((p) => p.config?.supervision?.l2AutoSendExperimental === true).length;
  bubbleAction(h, "toggle-autopilot"); await sleep(60);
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
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 9, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() };
    if (a.endsWith(":analyze")) return { ok: true, analysis: draftFinal, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  });
  await sleep(60);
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
  const ctrl = hooks.createAutopilotController({
    document: h.document, countdownSecs: 2,
    later: (fn) => { const id = ++timerSeq; pending.set(id, fn); return id; },
    cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async (draft) => { sends.push(draft); return { sent: true, filled: true }; },
    onSent: () => sentCbs++, onStallEscalate: () => escalates++,
  });
  const runTimers = () => { let guard = 0; while (pending.size && guard++ < 12) { const [id, fn] = pending.entries().next().value; pending.delete(id); fn(); } };
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5 };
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
  deep(sends, ["请补齐并自测"]); eq(sentCbs, 1); eq(ctrl.getState().active, false);
  r = ctrl.evaluateAndSchedule(base);
  eq(r.scheduled, false); eq(escalates, 1); includes(ctrl.getState().pausedReason, "连续 2 轮");
  r = ctrl.evaluateAndSchedule({ ...base, verdict: "complete" });
  eq(r.scheduled, true); ctrl.cancel();
  r = ctrl.evaluateAndSchedule(base);
  eq(r.scheduled, true); eq(escalates, 1); ctrl.dispose();
  eq(hooks.deriveMicroPill({ busyOp: "ask", verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 3, autopilotEnabled: true }).text, "⚡ 3s");
  eq(hooks.deriveMicroPill({ busyOp: null, verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 0, autopilotEnabled: true }), null);
});

const m8AutopilotHarness = async (analysis) => {
  let seq = 10;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) { await sleep(5); return { supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis, revision: 3, rounds: 1 };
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
  const { h, m, clicks } = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  await sleep(200);
  includes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停托管", "请补齐并自测");
  eq(clicks.send, 0); eq(clicks.stop, 0);
  await sleep(4000);
  eq(clicks.send, 1); eq(clicks.stop, 0);
  eq(m.calls.dispatch.at(-1).text, "请补齐并自测");
  ok(h.toasts.some((t) => t.includes("已自动发送")));
  excludes(bubble(h).innerHTML, "立即暂停托管");
});

test("M8 UI manual ■ 立即暂停托管 cancels countdown, keeps supervision, restores assist mode", async () => {
  const { h, m, clicks } = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  await sleep(200);
  includes(bubble(h).innerHTML, "立即暂停托管");
  bubbleAction(h, "autopilot-stop"); await sleep(80);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === false));
  includes(bubble(h).innerHTML, "已手动暂停托管");
  excludes(bubble(h).innerHTML, "立即暂停托管");
  includes(bubble(h).innerHTML, "○ 托管模式");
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
  const ctrl = hooks.createAutopilotController({
    document: h.document, countdownSecs: 2, scopeKey: () => scopeVal,
    later: (fn) => { const id = ++timerSeq; pending.set(id, fn); return id; }, cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async (draft, opts) => { sends.push({ draft, aborted: opts?.shouldAbort?.() === true }); return { sent: true, filled: true }; },
  });
  const runTimers = () => { let g = 0; while (pending.size && g++ < 12) { const [id, fn] = pending.entries().next().value; pending.delete(id); fn(); } };
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5 };
  scopeVal = null;
  eq(ctrl.evaluateAndSchedule(base).scheduled, false); // null scope at start: brake, never schedule
  scopeVal = "local/t1";
  eq(ctrl.evaluateAndSchedule(base).scheduled, true);
  scopeVal = null; // switched away before any route event invalidated the epoch
  runTimers(); await sleep(10);
  eq(sends.length, 0); eq(ctrl.getState().active, false);
  ctrl.dispose();
  // UI: identical switch via pathname + routeKey, deliberately NOT firing route handlers.
  const u = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  await sleep(200); includes(bubble(u.h).innerHTML, "立即暂停托管");
  u.h.window.location.pathname = "/_t3_env_/remote-env/t2";
  u.h.ctx.routeKey = () => "/_t3_env_/remote-env/t2"; u.h.ctx.currentThreadId = () => "t2";
  await sleep(3400);
  eq(u.clicks.send, 0); eq(u.clicks.stop, 0); eq(u.m.calls.dispatch.length, 0);
});

test("R2 P1-3 closing supervise during mode save must not be overwritten by the slow config:set reply", async () => {
  const gate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith("config:set") && p.config?.supervision?.l2AutoSendExperimental === true) await gate.promise;
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 5, state: "idle", changed: 0, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep(30);
  bubbleAction(h, "toggle-autopilot"); await sleep(30); // config:set now parked on the gate
  click(h, "supervise-stop"); await sleep(30); // user explicitly closes supervision meanwhile
  ok(rpcCalls(h, "supervise:stop").length >= 1);
  gate.resolve(); await sleep(80);
  eq(rpcCalls(h, "supervise:start").length, 0);
});

test("R2 P1-4 hardStop locks autopilot while the stop save is delayed; a fresh verdict cannot restart it", async () => {
  const h0 = await mounted(), hooks = h0.hooks;
  const m0 = h0.mountComposer();
  const ctrl = hooks.createAutopilotController({
    document: h0.document, countdownSecs: 2,
    fillOptions: () => ({ document: h0.document, editorElement: m0.editorEl }),
    safeSend: async () => ({ sent: true, filled: true }),
  });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5 };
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
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: seqN++, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(250);
  includes(bubble(h).innerHTML, "立即暂停托管");
  bubbleAction(h, "autopilot-stop"); await sleep(50);
  click(h, "refresh"); await sleep(150); // fresh automatic verdict while config:set is still parked
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "is-autopilot");
  eq(clicks.send, 0); eq(m.calls.dispatch.length, 0);
  gate.resolve(); await sleep(50); h.instance.dispose();
});

test("R2 P1-5 automatic translate_question returning complete+draft under waiting_user never auto-sends", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: "waiting_user", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "你选哪个方案？", refs: [], primary_action: { draft_prompt: "按方案 B 执行" } }, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer(); h.instance = await mountPlugin(h); await sleep(200);
  const analyze = rpcCalls(h, "analyze").at(-1);
  eq(analyze?.mode, "translate_question"); eq(analyze?.automatic, true);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停托管");
  includes(bubble(h).innerHTML, "等你回答");
  eq(m.calls.dispatch.length, 0);
});

test("R2 P1-6 dismissing the bubble (先不管 ×) cancels the running autopilot countdown", async () => {
  const { h, m, clicks } = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  await sleep(200); includes(bubble(h).innerHTML, "立即暂停托管");
  bubbleAction(h, "dismiss"); await sleep(3400);
  eq(clicks.send, 0); eq(clicks.stop, 0); eq(m.calls.dispatch.length, 0);
});

test("R3 P1-1 dismiss after fill cancels the pending send before the button becomes ready", { timeout: 6000 }, async (t) => {
  const { h, m, clicks, sendBtn } = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  t.after(() => h.instance.dispose());
  sendBtn.disabled = true;
  const filled = deferred(), dispatch = m.view.dispatch;
  m.view.dispatch = (tr) => { dispatch(tr); filled.resolve(); };
  await filled.promise;
  eq(m.calls.dispatch[0].text, "请补齐并自测");
  eq(clicks.send, 0);
  const ready = sleep(150).then(() => { sendBtn.disabled = false; });
  bubbleAction(h, "dismiss");
  await ready;
  await sleep(300);
  eq(clicks.send, 0); eq(clicks.stop, 0);
});

test("R3 P1-2 waiting_user refresh clears countdown without filling or sending while translation is pending", async (t) => {
  const { h, m, clicks } = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  const translation = deferred(), request = h.ctx.request;
  let translationStarted = false;
  t.after(() => { h.instance.dispose(); translation.resolve({}); });
  includes(bubble(h).innerHTML, "后自动发送给主 AI");
  h.ctx.request = (action, payload) => {
    if (action === "companion:thread:state") return candidate(11, "waiting_user");
    if (action === "companion:analyze" && payload.mode === "translate_question") { translationStarted = true; return translation.promise; }
    return request(action, payload);
  };
  click(h, "refresh"); await sleep(50);
  eq(translationStarted, true, "automatic translation is pending");
  excludes(bubble(h).innerHTML, "正在翻译 AI 的问题");
  await sleep(3300);
  eq(m.calls.dispatch.length, 0); eq(clicks.send, 0); eq(clicks.stop, 0);
  excludes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停托管");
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
  const ctrl = hooks.createAutopilotController({
    document: h.document, countdownSecs: 2,
    later: (fn) => { const id = ++timerSeq; pending.set(id, fn); return id; }, cancelTimer: (id) => pending.delete(id),
    fillOptions: () => ({ document: h.document, editorElement: m.editorEl }),
    safeSend: async () => ({ sent: true, filled: true }), onStallEscalate: () => escalates++,
  });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, draft: "请补齐并自测", rounds: 0, maxRounds: 5 };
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
  eq(host.style.left, "812px"); eq(host.style.top, "436px");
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
  includes(museRule, "width:80px", "height:74px");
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
  includes(anchorSrc, "rect.right - 88", "rect.top - 64", "rect.right - 66", "rect.top - 52");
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
    eq(listenerCount(editorEl, "input"), 1); eq((h.winListeners.pointermove || []).length, 1); eq(docTrack.count("visibilitychange"), 1);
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
    eq(docTrack.count("visibilitychange"), 0, "visibilitychange listener detached on skin switch");
    for (const id of [...typingIds, ...gazeIds, ...pokeIds]) eq(timers.pending.has(id), false, "hybrid timer/rAF cleared on suspend");
    eq(hybridBefore.dataset.hybridState, "idle", "transient poke/typing overlay cleared on suspend");
    ok(host.classList.contains("t3-comp-skin-claude"));
    // position()/refresh equivalent + input while claude-pixel: silent, no typing, no fresh 2400ms timer.
    const snap = new Set(timers.pending.keys());
    editorEl.value = "still typing"; editorEl.dispatch("input", { target: editorEl });
    await fireVisible();
    eq(hybridBefore.dataset.hybridState, "idle");
    eq(newByDelay(snap, [2400]).length, 0, "no typing timer created while claude-pixel");
    eq(listenerCount(editorEl, "input"), 0); eq(docTrack.count("visibilitychange"), 0);
    // Back to muse-3d: clean idle, listeners rebind, typing responds again.
    await change(h, "Skin", "muse-3d"); await fireVisible();
    const hybrid2 = hybridEl(); ok(hybrid2);
    eq(hybrid2.dataset.hybridState, "idle", "clean idle after back-switch (no stale poke/typing)");
    eq(listenerCount(editorEl, "input"), 1); eq((h.winListeners.pointermove || []).length, 1); eq(docTrack.count("visibilitychange"), 1);
    editorEl.value = "again"; editorEl.dispatch("input", { target: editorEl }); await sleep(10);
    eq(hybrid2.dataset.hybridState, "typing");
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
  includes(ghost.textContent, "下一步 补齐自测", "⇥ Tab");
  eq(editorEl.getAttribute("placeholder"), null);
  let prevented = false;
  editorEl.dispatch("keydown", { key: "Tab", target: editorEl, preventDefault() { prevented = true; }, stopImmediatePropagation() {} });
  eq(prevented, true);
  deep(fills, ["下一步\n补齐自测"]);
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  eq(editorEl.getAttribute("placeholder"), "输入消息…");
  eq(ctrl.show("再推进一步", { sequence: 7 }), false);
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

test("Wave2B minimal auto: stale history zero auto analyze; fresh candidate_done director once, propose_next_scope=milestone ghost silent no bubble; ready_to_close silent", async () => {
  const runCase = async (final, lastMs) => {
    const h = createHarness({
      rpcHandler: async (a, p) => {
        if (a.endsWith("thread:state")) {
          return {
            supervising: true,
            sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 },
            analyzedThrough: 5,
            revision: 3,
            rounds: 0,
            muted: false,
            ctoMode: "milestone",
            lastMessageAtMs: lastMs,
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
  eq(autoFresh.length, 1);
  eq(autoFresh[0].mode, "director");
  eq(autoFresh[0].automatic, true);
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
  eq(autoReady.length, 1);
  eq(autoReady[0].mode, "director");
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

test("Wave2B minimal bubble: neo icons, memory book 4 sections, cto setMode RPC, director ask", async () => {
  const h = await mounted((a, p) =>
    a.endsWith("brief:setMode")
      ? { ok: true, brief: { ...BRIEF, ctoMode: p.ctoMode }, markdown: BRIEF_MARKDOWN }
      : defaultRpc(a, p),
  );
  h.mountComposer();
  openBubble(h);
  await sleep();
  includes(
    bubble(h).innerHTML,
    'data-bubble-action="quick-advisor"',
    'data-bubble-action="toggle-memory-book"',
    'data-bubble-action="toggle-quick-settings"',
    "稳健·成熟",
    "高频·探索",
    "输入你的目标，或随时问现在在干嘛…",
    'data-bubble-action="bubble-ask"',
  );
  excludes(bubble(h).innerHTML, "看现在进度", "验收这一轮", "预测下一步", "翻译 AI 提问", "请外援梳理", "帮我说清楚", "问小助手");
  bubbleAction(h, "toggle-memory-book");
  await sleep();
  includes(bubble(h).innerHTML, "📌 我的要求与红线", "📊 当前实况与进度", "⚠️ 遗漏与风险", "🧠 最新借脑梳理", "千万别动老数据", "导出按钮还没测通", "交接进度给新对话");
  bubbleAction(h, "toggle-memory-book");
  await sleep();
  bubbleAction(h, "cto-mode-explore");
  await sleep();
  const sm = rpcCalls(h, "brief:setMode").at(-1);
  ok(sm);
  eq(sm.ctoMode, "explore");
  eq(sm.threadId, "t1");
  const el = setBubbleInput(h, "我现在该干嘛");
  submitBubble(h, el);
  await sleep();
  const call = rpcCalls(h, "analyze").at(-1);
  eq(call.mode, "director");
  eq(call.automatic, false);
  eq(call.text, "我现在该干嘛");
  ok(Array.isArray(call.history));
});

test("Wave2B autopilot decisionKind: propose schedules, ready stops, ask_decision pauses, high-risk brakes; UI ready_to_close toasts and never sends", async () => {
  const h = await mounted();
  const m = h.mountComposer();
  const ctrl = h.hooks.createAutopilotController({ document: h.document, countdownSecs: 3 });
  const base = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "complete", draft: "请继续下一步", rounds: 0, maxRounds: 5 };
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
  eq(hooks.deriveMicroPill({ ...base, verdict: "waiting_user" }).text, "?");
  eq(hooks.deriveMicroPill({ ...base, decisionKind: "ask_decision" }).text, "?");
  eq(hooks.deriveMicroPill({ ...base, autopilotSecs: 3 }).text, "⚡ 3s");
  eq(hooks.deriveMicroPill(base), null);
  eq(hooks.humanizeAdvisorTrigger("consecutive_missing", (zh) => zh), "连续遗漏，已借脑诊断");
  eq(hooks.humanizeAdvisorTrigger("large_diff_drift", (zh) => zh), "改动偏大，已借脑防偏航");
});

// ---- Wave 2B R2 (Astra R1 P1-1..P1-6 + NOTE1..3): red before the fix ----
const missingFinalR2 = { type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } };

test("Wave2B R2 P1-1: closing bubble via toggle or Enter Ask cancels autopilot countdown", async () => {
  const a = await m8AutopilotHarness(missingFinalR2);
  await sleep(250); includes(bubble(a.h).innerHTML, "立即暂停托管");
  openBubble(a.h); await sleep(3400);
  eq(a.clicks.send, 0); eq(a.m.calls.dispatch.length, 0);
  a.h.instance.dispose(); a.m.shell.remove();
  const b = await m8AutopilotHarness(missingFinalR2);
  await sleep(250); includes(bubble(b.h).innerHTML, "立即暂停托管");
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
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  } });
  const hh = mk(); const mm = hh.mountComposer();
  mm.view.dispatch = (tr) => { mm.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); mm.view.state.doc = makeDoc(tr._text, false); };
  const clicks2 = { send: 0 };
  const sendBtn2 = hh.document.createElement("button"); sendBtn2.setAttribute("aria-label", "发送消息"); sendBtn2.click = () => clicks2.send++; mm.shell.appendChild(sendBtn2);
  hh.instance = await mountPlugin(hh); await sleep(250);
  includes(bubble(hh).innerHTML, "立即暂停托管");
  local(hh, "t2"); await sleep(400);
  ok(rpcCalls(hh, "analyze").filter((p) => p.automatic).length >= 2);
  excludes(bubble(hh).innerHTML, "立即暂停托管", "后自动发送给主 AI");
  eq(clicks2.send, 0); eq(mm.calls.dispatch.length, 0);
  hh.instance.dispose(); mm.shell.remove();
});

test("Wave2B R2 P1-3: complete+empty draft under propose_next_scope hard-stops and disarms autopilot", async () => {
  let seq = 10, step = 0;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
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
  excludes(bubble(h).innerHTML, "立即暂停托管", "后自动发送给主 AI");
  eq(clicks.send, 0); eq(m.calls.dispatch.length, 0);
  h.instance.dispose(); m.shell.remove();
});

test("Wave2B R2 P1-4: changed=0 sequence advance and cross-thread running edge never auto-analyze stale history", async () => {
  let seq = 10, changed = 0;
  const staleMs = Date.now() - 3600_000;
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: seq, state: "candidate_done", changed, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: staleMs };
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

test("Wave2B R2 P1-5: auto-supervise start, idle same-sequence, and advisor round all reach round-end prediction", async () => {
  const a = createHarness({ rpcHandler: async (x, p) => {
    if (x.endsWith("supervise:start")) return { ok: true, supervising: true };
    if (x.endsWith("thread:state")) return { supervising: false, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (x.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(x, p);
  } });
  const am = a.mountComposer(); a.instance = await mountPlugin(a); await sleep(250);
  eq(rpcCalls(a, "analyze").filter((p) => p.automatic).length, 1);
  a.instance.dispose(); am.shell.remove();

  const mkIdle = (withHint) => createHarness({ rpcHandler: async (x, p) => {
    if (x.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: "idle", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000,
      advisorHint: withHint ? { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 } : null };
    if (x.endsWith(":analyze")) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    return defaultRpc(x, p);
  } });
  const b = mkIdle(false); const bm = b.mountComposer(); b.instance = await mountPlugin(b); await sleep(250);
  const ba = rpcCalls(b, "analyze").filter((p) => p.automatic);
  eq(ba.length, 1); eq(ba[0].mode, "director");
  b.instance.dispose(); bm.shell.remove();

  const c = mkIdle(true); const cm = c.mountComposer(); c.instance = await mountPlugin(c); await sleep(300);
  eq(rpcCalls(c, "advisor:run").filter((p) => p.automatic).length, 1);
  const ca = rpcCalls(c, "analyze").filter((p) => p.automatic);
  eq(ca.length, 1); eq(ca[0].mode, "director");
  c.instance.dispose(); cm.shell.remove();
});

test("Wave2B R2 P1-6: auto-started supervision is stopped on thread switch and on dispose", async () => {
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
  ok(rpcCalls(h2, "supervise:stop").some((p) => p.threadId === "t1"));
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
  eq(rpcCalls(h2, "advisor:run").filter((p) => p.automatic).length, 1);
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
  deep(trace, ["start:t1", "stop:t1", "start:t2", "stop:t2"]);
  deep(beforeReply, ["start:t1"]);
  deep(beforeDisposeReply, trace.slice(0, 3));
  deep(rpcCalls(h, "supervise:stop"), rpcCalls(h, "supervise:start"));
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
  eq(active.size, 0);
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
  deep(rpcCalls(h, "supervise:stop").map(p => p.projectRoot), ["/tmp/proj", "/tmp/w2"]);
});

test("Wave2B R3 P1-6: switching before a queued manual stop runs still cleans up the auto slot", async () => {
  const start = deferred();
  const h = await mounted((a, p) => a.endsWith("supervise:start") ? start.promise : defaultRpc(a, p));
  click(h, "supervise-stop");
  local(h, "t2");
  start.resolve({ ok: true, supervising: true }); await flushRpc();
  h.instance.dispose(); await flushRpc();
  deep(rpcCalls(h, "supervise:stop").map(p => p.threadId), ["t1", "t2"]);
});

test("Wave4B: default max effort, 3 backends (muse-code/codex/claude-code), and composer pickers sync", async () => {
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
  const backendSel = bubble(h).querySelector('[data-bubble-setting="backend"]');
  ok(backendSel); eq(backendSel.tagName, "SELECT");
  eq(backendSel.value, "codex");
  ok(backendSel.children.some((o) => o.value === "codex"));

  backendSel.value = "claude-code";
  bubble(h).dispatch("change", { target: backendSel }); await sleep();
  const ccPatch = rpcCalls(h, "config:set").at(-1).config;
  eq(ccPatch.backend, "claude-code"); eq(ccPatch.modelId, "muse/muse-ember-1.1[1m]"); eq(ccPatch.effort, "max");

  const effortSel = bubble(h).querySelector('[data-bubble-setting="effort"]');
  ok(effortSel); eq(effortSel.tagName, "SELECT");
  effortSel.value = "high";
  bubble(h).dispatch("change", { target: effortSel }); await sleep();
  eq(rpcCalls(h, "config:set").at(-1).config.effort, "high");

  bubbleAction(h, "toggle-quick-settings"); await sleep();
  includes(bubble(h).innerHTML, 'option value="claude-code" selected');
  h.instance.dispose();
});

test("Wave4B: sidechat default, welcome canvas, starter-next director ask, and body deduplication", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root); ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));
  const css = h.styles.join("\n");
  includes(css, ".t3-comp-bubble.is-sidechat{position:fixed;top:52px;right:12px;bottom:14px;width:416px", ".t3-comp-bubble.is-floating{position:fixed;right:16px;bottom:88px;width:400px");
  const baseRule = css.match(/\.t3-comp-bubble\{([^}]*)\}/)?.[1] ?? "";
  includes(baseRule, "width:392px");

  const welcomeHtml = bubble(h).innerHTML;
  includes(welcomeHtml, "老板好，今天先看哪块？", "我是你的技术总裁。随时问我团队在忙啥、有没有跑偏，或直接说说你的新想法", 'data-bubble-action="starter-progress"', 'data-bubble-action="starter-check"', 'data-bubble-action="starter-next"');

  bubbleAction(h, "starter-next"); await sleep();
  const call = rpcCalls(h, "analyze").at(-1);
  ok(call); eq(call.mode, "director"); ok(call.text.includes("下一步"));
  const afterHtml = bubble(h).innerHTML;
  eq(afterHtml.split("还差自测").length - 1, 1);
  includes(afterHtml, 'data-bubble-action="primary"', 'data-bubble-action="evidence"');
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

  bubbleAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-sidechat")); ok(!root.classList.contains("is-floating"));
  bubbleAction(h, "toggle-dock"); await sleep();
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
  bubbleAction(h, "toggle-quick-settings"); await sleep();
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const advisorBefore = rpcCalls(h, "advisor:run").length;
  const refreshBefore = rpcCalls(h, "brief:refresh").length;
  const configBefore = rpcCalls(h, "config:set").length;
  const backendSel = bubble(h).querySelectorAll('[data-bubble-setting="backend"]').at(-1);
  ok(backendSel);
  backendSel.value = "codex";
  bubble(h).dispatch("change", { target: backendSel }); await sleep(20);
  eq(rpcCalls(h, "config:set").length, configBefore + 1);
  const askBtn = bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
  ok(askBtn); eq(askBtn.disabled, true);
  const effortSel = bubble(h).querySelectorAll('[data-bubble-setting="effort"]').at(-1);
  ok(effortSel); eq(effortSel.disabled, true); eq(backendSel.disabled, true);
  ok(bubble(h).querySelectorAll('[data-bubble-setting="backend"]').every((s) => s.disabled === true), "every backend select disabled while config in flight");
  ok(bubble(h).querySelectorAll('[data-bubble-setting="model"]').every((s) => s.disabled === true), "every model select disabled while config in flight");
  setBubbleInput(h, "配置中提问");
  bubbleAction(h, "bubble-ask"); await sleep(20);
  eq(rpcCalls(h, "analyze").length, analyzeBefore);
  eq(bubbleInput(h).value, "配置中提问");
  bubbleAction(h, "quick-advisor"); await sleep(20);
  eq(rpcCalls(h, "advisor:run").length, advisorBefore);
  bubbleAction(h, "bubble-handoff"); await sleep(20);
  eq(rpcCalls(h, "brief:refresh").length, refreshBefore);
  gate.resolve(); await sleep(40);
  eq(askBtn.disabled, false);
  eq(backendSel.disabled, false);
  eq(backendSel.value, "codex");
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
  const backendSel = bubble(h).querySelector('[data-bubble-setting="backend"]');
  const effortSel = bubble(h).querySelector('[data-bubble-setting="effort"]');
  ok(backendSel); ok(effortSel);
  backendSel.value = "codex";
  bubble(h).dispatch("change", { target: backendSel }); await sleep(20);
  eq(rpcCalls(h, "config:set").length, 0);
  eq(backendSel.value, "muse-code");
  effortSel.value = "low";
  bubble(h).dispatch("change", { target: effortSel }); await sleep(20);
  eq(rpcCalls(h, "config:set").length, 0);
  eq(effortSel.value, "max");
  gate.resolve(); await sleep(30);
  eq(rpcCalls(h, "config:set").length, 0);
  backendSel.value = "codex";
  bubble(h).dispatch("change", { target: backendSel }); await sleep(30);
  eq(rpcCalls(h, "config:set").length, 1);
  eq(rpcCalls(h, "config:set").at(-1).config.backend, "codex");
  h.instance.dispose();
});

test("Wave4B R2 P1-03: autopilot bar fixed outside scroll container; scroll preserved except on new turns", async () => {
  const { h, m } = await m8AutopilotHarness({ type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: "请补齐并自测" } });
  await sleep(200);
  const html = bubble(h).innerHTML;
  const controlIdx = html.indexOf("t3-comp-control-bar");
  const autopilotIdx = html.indexOf("t3-comp-autopilot-bar");
  const scrollIdx = html.indexOf("t3-comp-bubble-scroll");
  ok(controlIdx >= 0 && autopilotIdx > controlIdx && scrollIdx > autopilotIdx, "autopilot bar must sit between controlBar and scroll div");
  includes(html, "立即暂停托管");
  h.instance.dispose(); m.shell.remove();
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  includes(renderSrc, 'controlBar + autopilotBar + `<div class="t3-comp-bubble-scroll">` + scrollBody + quickSettings');
  excludes(renderSrc, '`<div class="t3-comp-bubble-scroll">` + autopilotBar + scrollBody');
  const bubbleSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble.ts"), "utf8");
  includes(bubbleSrc, "lastTurnsCount", "prevScrollTop", "nextTurnsCount > lastTurnsCount", "Math.min(prevScrollTop, sc.scrollHeight)");
  ok((bubbleSrc.split("lastTurnsCount = 0").length - 1) >= 2, "lastTurnsCount reset in hide() and dispose()");
});

test("Wave4B R2 NOTE-1: ask body deduped via bodyInTurns only; later verdict with same text still shows body", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "starter-next"); await sleep();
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
  includes(renderSrc, "!cleanDraft", "!vm.primaryLabel", "!vm.evidenceText", "!vm.statusText", "vm.refs.length === 0");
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
  const renderSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-render.ts"), "utf8");
  const bubbleSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble.ts"), "utf8");
  includes(flowSrc, 'state.busyOp === "config"', "isConfigBusy", "isOpBusy", "isAnyBusy()", "busy: isAnyBusy()");
  ok((flowSrc.split("if (isConfigBusy()) return;").length - 1) >= 4, "config-busy entry guards on analyze/rewrite/advisor/handoff");
  includes(bubbleSrc, "setSelectDisabled");
  ok((renderSrc.split('data-bubble-setting="backend"${busyDisabledAttr}').length - 1) >= 2, "backend selects busy-disabled in quick settings and bottom bar");
  ok((renderSrc.split('data-bubble-setting="effort"${busyDisabledAttr}').length - 1) >= 2, "effort selects busy-disabled in quick settings and bottom bar");
  includes(renderSrc, 'data-bubble-setting="model"${busyDisabledAttr}');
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
    h.mountComposer(); openBubble(h); bubbleAction(h, "toggle-quick-settings");
    const setting = name => bubble(h).querySelectorAll(`[data-bubble-setting="${name}"]`).at(-1);
    const askBtn = bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
    const backend = setting("backend"), effort = setting("effort");
    backend.value = "codex";
    bubble(h).dispatch("change", { target: backend });
    await flushRpc();
    eq(rpcCalls(h, "config:set").length, 1);
    eq(rpcCalls(h, "config:set")[0].config.backend, "codex");
    eq(askBtn.disabled, true);

    const toggle = setting("supervising");
    eq(toggle.checked, supervise === "stop");
    const before = rpcCalls(h, "supervise:" + supervise).length;
    toggle.checked = !toggle.checked;
    bubble(h).dispatch("change", { target: toggle });
    await flushRpc();
    eq(rpcCalls(h, "supervise:" + supervise).length, before + 1);
    eq(setting("supervising").checked, supervise === "start");
    eq(askBtn.disabled, true, "supervision finished before config:set");
    eq(backend.disabled, true); eq(effort.disabled, true);
    const dynamic = bubble(h).querySelector(".t3-comp-bubble-dynamic");
    for (const key of ["backend", "model", "effort"]) includes(dynamic.innerHTML, `data-bubble-setting="${key}" disabled`);
    effort.value = "low";
    bubble(h).dispatch("change", { target: effort });
    eq(effort.value, cfg.effort);

    bubbleAction(h, "toggle-quick-settings");
    eq(bubble(h).querySelector('[data-bubble-action="starter-next"]').disabled, true);
    bubbleAction(h, "starter-next");
    const draft = "切换底座时保留这句";
    const el = setBubbleInput(h, draft);
    bubbleAction(h, "bubble-ask"); submitBubble(h, el);
    bubbleAction(h, "bubble-handoff");
    click(h, "analyze"); click(h, "advisor-run");
    input(h, "RewriteText", draft); click(h, "rewrite-submit");
    await flushRpc();
    for (const action of ["analyze", "advisor:run", "rewrite", "brief:refresh"]) eq(rpcCalls(h, action).length, 0, action);
    eq(bubbleInput(h).value, draft);

    gate.resolve(); await flushRpc();
    eq(rpcCalls(h, "config:set").length, 1);
    eq(askBtn.disabled, false); eq(backend.disabled, false); eq(effort.disabled, false);
    eq(backend.value, succeeds ? "codex" : "muse-code");
    eq(backend.value, cfg.backend); eq(effort.value, cfg.effort);
    bubbleAction(h, "toggle-quick-settings");
    for (const value of [cfg.backend, cfg.modelId, cfg.effort]) includes(dynamic.innerHTML, `option value="${value}" selected`);
    eq(bubbleInput(h).value, draft);
    bubbleAction(h, "bubble-ask"); await flushRpc();
    eq(rpcCalls(h, "analyze").length, 1);
    eq(rpcCalls(h, "analyze")[0].text, draft);
    includes(bubble(h).innerHTML, "还差自测");
  });
}

// ---- Wave 5: background auto ops never lock manual send; supervision order; ghost visibility; zero-seam mascot ----
test("Wave5 P1: hanging automatic advisor never locks send/selectors; manual ask preempts via companion:cancel before analyze", async () => {
  const gate = deferred();
  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const h = await mounted(async (a, p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, advisorHint: hint, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 3600_000 };
    if (a.endsWith("advisor:run") && p.automatic) await gate.promise;
    return defaultRpc(a, p);
  });
  await sleep(60);
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 1);
  excludes(bubble(h).innerHTML, "正在请 Gemini.app Neon 外援深度梳理");
  h.mountComposer(); openBubble(h); await sleep(20);
  excludes(bubble(h).innerHTML, "正在请 Gemini.app Neon 外援深度梳理");
  const askBtn = () => bubble(h).querySelector('[data-bubble-action="bubble-ask"]');
  const sel = (name) => bubble(h).querySelectorAll(`[data-bubble-setting="${name}"]`);
  ok(askBtn()); eq(askBtn().disabled, false);
  ok(sel("backend").length >= 1); ok(sel("backend").every((s) => s.disabled === false));
  ok(sel("effort").length >= 1); ok(sel("effort").every((s) => s.disabled === false));
  const starter = bubble(h).querySelector('[data-bubble-action="starter-next"]');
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

test("Wave5 P2: supervision runs director before advisor; director-ineligible still reaches advisor", async () => {
  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const mk = (trace, analyzedThrough, state) => createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state, changed: 1, blocked: 0 }, analyzedThrough, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000, advisorHint: hint };
    if (a.endsWith(":analyze")) trace.push(`analyze:${p.mode}`);
    if (a.endsWith("advisor:run")) trace.push("advisor");
    return a.endsWith(":analyze") ? { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 } : defaultRpc(a, p);
  } });
  const trace1 = [];
  const h1 = mk(trace1, 5, "candidate_done");
  const m1 = h1.mountComposer(); h1.instance = await mountPlugin(h1); await sleep(300);
  deep(trace1, ["analyze:director", "advisor"]);
  h1.instance.dispose(); m1.shell.remove();
  const trace2 = [];
  const h2 = mk(trace2, 10, "idle");
  const m2 = h2.mountComposer(); h2.instance = await mountPlugin(h2); await sleep(300);
  deep(trace2, ["advisor"]);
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
  const opsSrc = fs.readFileSync(path.join(REPO, "hud-ui/src/companion/bubble-ops.ts"), "utf8");
  excludes(opsSrc, '"···"');
  const base = { busyOp: null, verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 0, autopilotEnabled: false };
  eq(h.hooks.deriveMicroPill({ ...base, busyOp: "advisor" }), null);
  eq(h.hooks.deriveMicroPill({ ...base, busyOp: "analyze" }), null);
  h.instance.dispose();
});

// ---- Wave 5 R2: cancel barrier / automatic ownership / countdown draft lock (red before the fix) ----
test("Wave5 R2 P1-01: manual analyze waits for the cancel barrier; cancel or thread-switch during the wait never emits it", async () => {
  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const mkHanging = async () => {
    const advisorGate = deferred(), cancelGate = deferred();
    const h = await mounted(async (a, p) => {
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, advisorHint: hint, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 3600_000 };
      if (a.endsWith("advisor:run") && p.automatic) await advisorGate.promise;
      if (a === "companion:cancel") await cancelGate.promise;
      return defaultRpc(a, p);
    });
    await sleep(60);
    eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 1);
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

test("Wave5 R2 P1-02: consecutive_missing advisor survives the outer director finally; manual send cancels it exactly once before analyze", async () => {
  let seq = 10;
  const advisorGate = deferred();
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
    if (a.endsWith(":analyze") && p.automatic) return { ok: true, analysis: missingFinalR2, revision: 3, rounds: 1 };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "complete", text: "手动问询已发出", refs: [], primary_action: null }, revision: 3, rounds: 1 };
    if (a.endsWith("advisor:run") && p.automatic) { eq(p.trigger, "consecutive_missing"); await advisorGate.promise; }
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0 };
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(250);
  includes(bubble(h).innerHTML, "立即暂停托管");
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 0);
  seq = 11; click(h, "refresh"); await sleep(200);
  eq(rpcCalls(h, "analyze").filter((p) => p.automatic && p.mode === "director").length, 2);
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 1);
  eq(h.instance.snapshot().companionBusy, "advisor", "outer director finally must not clear the inner consecutive_missing advisor");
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

test("Wave5 R2 P1-03: autopilot countdown preview and auto-send stay locked to the pending draft despite a later automatic advisor draft", async () => {
  const DRAFT_A = "托管草稿甲AAA请补齐自测";
  const DRAFT_B = "外援草稿乙BBB请这样补齐";
  const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000, advisorHint: hint };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差补测", refs: [], primary_action: { draft_prompt: DRAFT_A } }, revision: 3, rounds: 1 };
    if (a.endsWith("advisor:run") && p.automatic) return { ok: true, advice: { summary: "外援摘要乙", driftDetected: false, memoryHygieneNeeded: false, nextSuggestion: "外援建议乙BBB", draftPrompt: DRAFT_B }, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    return defaultRpc(a, p);
  } });
  const m = h.mountComposer();
  m.view.dispatch = (tr) => { m.calls.dispatch.push({ text: tr._text, from: tr._from, to: tr._to, metas: { ...tr.metas } }); m.view.state.doc = makeDoc(tr._text, false); };
  const clicks = { send: 0, stop: 0 };
  const stopBtn = h.document.createElement("button"); stopBtn.setAttribute("aria-label", "停止"); stopBtn.click = () => clicks.stop++; m.shell.appendChild(stopBtn);
  const sendBtn = h.document.createElement("button"); sendBtn.setAttribute("aria-label", "发送消息"); sendBtn.click = () => clicks.send++; m.shell.appendChild(sendBtn);
  h.instance = await mountPlugin(h); await sleep(500);
  eq(rpcCalls(h, "advisor:run").filter((p) => p.automatic).length, 1);
  includes(bubble(h).innerHTML, "立即暂停托管", DRAFT_A);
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
  bubbleAction(h, "quick-advisor"); await sleep(0);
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
  bubbleAction(h, "quick-advisor");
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
  bubbleAction(h, "quick-advisor");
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

test("Wave6B: humanizeAdvisorTrigger project_bootstrap + advisorRunning/nextTurns banner narrowing", async () => {
  const { hooks } = await mounted();
  eq(hooks.humanizeAdvisorTrigger("project_bootstrap", (zh) => zh), "首次项目基线梳理");
  const hRun = await mounted((a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), advisorHint: W6B_HINT_RUNNING } : defaultRpc(a, p));
  hRun.mountComposer(); openBubble(hRun); await sleep();
  bubbleAction(hRun, "view-steward"); await sleep();
  includes(bubble(hRun).innerHTML, "项目总管正在后台全面盘点进度与文档，不影响我们聊天");
  const hNext = await mounted((a, p) => a.endsWith("thread:state") ? { ...defaultRpc(a, p), advisorHint: { ...W6B_HINT_RUNNING, advisorRunning: false, nextAdvisorTurnsRemaining: 7.6 } } : defaultRpc(a, p));
  hNext.mountComposer(); openBubble(hNext); await sleep();
  bubbleAction(hNext, "view-steward"); await sleep();
  includes(bubble(hNext).innerHTML, "项目总管待命中 · 再聊 8 轮自动全面盘点一次");
  const hDef = await mounted();
  hDef.mountComposer(); openBubble(hDef); await sleep();
  bubbleAction(hDef, "view-steward"); await sleep();
  includes(bubble(hDef).innerHTML, "聊满 20 轮自动全面盘点一次");
});

test("Wave6B: dual view tabs, anchored badge, Chinese steward cards, toggle-memory-book sync", async () => {
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  includes(bubble(h).innerHTML, "t3-comp-view-tabs", "💬 当前会话", "🧭 项目总管", 'data-bubble-action="view-chat"', 'data-bubble-action="view-steward"', "t3-comp-view-badge");
  ok(bubble(h).innerHTML.includes('class="t3-comp-view-badge">2<'), "badge shows anchored count 2");
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "🔴 红线", "🔄 改要求", "替代旧要求", "绝不推倒老库", "报表改走清爽风", "一键全部钉进项目 (2)", "📌 我的要求与红线", "📊 当前实况与进度", "⚠️ 遗漏与风险", "🧠 最新借脑梳理");
  excludes(bubble(h).innerHTML, "correction require", "prohibition forbid");
  bubbleAction(h, "view-chat"); await sleep();
  excludes(bubble(h).innerHTML, "一键全部钉进项目");
  bubbleAction(h, "toggle-memory-book"); await sleep();
  includes(bubble(h).innerHTML, "一键全部钉进项目");
});

test("Wave6B: inline auto-memory capsule in chat view with pin/forget, max 2, hidden on welcome", async () => {
  const third = { ...W6B_CLAIM_A, id: "w6c", text: "第三条自动记忆" };
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A, { ...W6B_CLAIM_B, supersedesId: null }, third] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  excludes(bubble(h).innerHTML, "t3-comp-mem-strip");
  setBubbleInput(h, "绝不推倒老库"); bubbleAction(h, "bubble-ask"); await sleep(80);
  includes(bubble(h).innerHTML, "t3-comp-mem-strip", "已自动记下", "钉进项目", "别记");
  eq(bubble(h).innerHTML.split("已自动记下").length - 1, 2, "strip shows at most 2 recent anchored human claims");
  ok(bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'));
  ok(bubble(h).querySelector('[data-bubble-action="steward-forget-claim"]'));
});

test("Wave6B: pin claim consumes confirm brief and stale brief:get cannot overwrite it", async () => {
  const gate = deferred(); let briefGets = 0; let serverBrief = BRIEF;
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("brief:get")) { briefGets++; return briefGets === 2 ? gate.promise.then(() => ({ ok: true, brief: BRIEF, markdown: BRIEF_MARKDOWN })) : { ok: true, brief: serverBrief, markdown: BRIEF_MARKDOWN }; }
    if (a.endsWith("ledger:confirm")) { serverBrief = W6B_BRIEF_NEW; return { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" }; }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  click(h, "refresh"); await sleep(30);
  bubbleAction(h, "steward-pin-claim"); await sleep(80);
  eq(rpcCalls(h, "ledger:confirm").at(-1)?.id, "w6a");
  includes(bubble(h).innerHTML, "六B新沉淀红线");
  gate.resolve(); await sleep(80);
  includes(bubble(h).innerHTML, "六B新沉淀红线");
  ok(h.toasts.some((t) => t.includes("已钉进项目红线")));
});

test("Wave6B: pin-all serial, forget by id, quick-add rule via click + Enter, dismiss rule", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
    if (a.endsWith("ledger:confirm")) return { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    if (a.endsWith("ledger:forget")) return { ok: true, revision: 10, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    if (a.endsWith("brief:promote")) return { ok: true, brief: { ...W6B_BRIEF_NEW, confirmedRules: [...W6B_BRIEF_NEW.confirmedRules, { id: "rule-added6b", text: p.text, kind: "goal", polarity: "require" }] }, markdown: "# 六B交接" };
    if (a.endsWith("brief:dismiss")) return { ok: true, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    if (a.endsWith("brief:get")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-pin-all"); await sleep(200);
  deep(rpcCalls(h, "ledger:confirm").map((p) => p.id), ["w6a", "w6b"]);
  ok(h.toasts.some((t) => t.includes("已将 2 条全部沉淀进项目总管")));
  bubbleAction(h, "steward-forget-claim"); await sleep(120);
  eq(rpcCalls(h, "ledger:forget").at(-1)?.id, "w6a");
  eq(rpcCalls(h, "ledger:forget").at(-1)?.term, undefined);
  ok(h.toasts.some((t) => t.includes("已撤回这条记忆")));
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "quick-add rule input present");
  inp.value = "随手红线XYZ"; bubbleAction(h, "steward-add-rule"); await sleep(120);
  eq(rpcCalls(h, "brief:promote").at(-1)?.text, "随手红线XYZ");
  ok(h.toasts.some((t) => t.includes("已记入跨会话项目红线")));
  const analyzeBefore = rpcCalls(h, "analyze").length;
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp2, "quick-add rule input re-rendered");
  inp2.value = "回车红线ABC"; submitBubble(h, inp2); await sleep(120);
  eq(rpcCalls(h, "brief:promote").at(-1)?.text, "回车红线ABC");
  eq(rpcCalls(h, "analyze").length, analyzeBefore);
  bubbleAction(h, "steward-dismiss-rule"); await sleep(120);
  eq(rpcCalls(h, "brief:dismiss").at(-1)?.id, "rule-1");
});

// ---- Wave 6B R2: scope snapshot, exact-id forget, draft/focus survival, busy lock, write-seq, evidence, remote copy, unicode, dark badges ----
test("Wave6B R2 P1-2: steward forget sends exact claim id, never term", async () => {
  const h = await mounted((a, p) =>
    a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] }
    : a.endsWith("ledger:forget") ? { ok: true, revision: 10, brief: W6B_BRIEF_NEW, markdown: "# x" }
    : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-forget-claim"); await sleep(120);
  const call = rpcCalls(h, "ledger:forget").at(-1);
  eq(call?.id, "w6a");
  eq(call?.term, undefined);
});

test("Wave6B R2 P1-1: pin-all aborts before next confirm when live scope switches mid-flight", async () => {
  const gate = deferred(); let confirms = 0;
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
    if (a.endsWith("ledger:confirm")) { confirms++; return confirms === 1 ? gate.promise.then(() => ({ ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# x" })) : { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# x" }; }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-pin-all"); await sleep(40);
  eq(rpcCalls(h, "ledger:confirm").length, 1);
  h.ctx.state.context = { threadId: "t-other", environmentId: "local", projectRoot: "/tmp/t-other" };
  h.ctx.state.projectRoot = "/tmp/t-other"; h.ctx.state.threadId = "t-other"; h.ctx.currentThreadId = () => "t-other";
  gate.resolve(); await sleep(160);
  eq(rpcCalls(h, "ledger:confirm").length, 1, "old claim must never be confirmed into the new thread");
  ok(!h.toasts.some((t) => t.includes("全部沉淀")), "no pin-all toast after scope switch");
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
    if (a.endsWith("brief:promote")) { const e = new Error("bad params"); e.code = "INVALID_PARAMS"; throw e; }
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "失败也要留住"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(140);
  eq(rpcCalls(h, "brief:promote").length, 1);
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]');
  eq(inp2?.value, "失败也要留住");
  const html = bubble(h).innerHTML;
  ok(html.includes("t3-comp-bubble-error"), "error alert rendered in steward view");
  ok(html.indexOf("t3-comp-bubble-error") < html.indexOf("t3-comp-memory-book"), "error renders above the memory book");
});

test("Wave6B R2 P1-3: successful add-rule clears the draft only after success", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("brief:promote")) return { ok: true, brief: { ...W6B_BRIEF_NEW, confirmedRules: [...W6B_BRIEF_NEW.confirmedRules, { id: "rule-ok6b", text: p.text, kind: "goal", polarity: "require" }] }, markdown: "# x" };
    if (a.endsWith("brief:get")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: "# x" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "成功后清空"; bubble(h).dispatch("input", { target: inp });
  bubbleAction(h, "steward-add-rule"); await sleep(140);
  eq(rpcCalls(h, "brief:promote").at(-1)?.text, "成功后清空");
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]');
  eq(inp2?.value, "");
});

test("Wave6B R2 P1-4: double forget click is locked to a single RPC", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
    if (a.endsWith("ledger:forget")) return gate.promise.then(() => ({ ok: true, revision: 10, brief: W6B_BRIEF_NEW, markdown: "# x" }));
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-forget-claim"); await sleep(30);
  bubbleAction(h, "steward-forget-claim"); await sleep(30);
  gate.resolve(); await sleep(160);
  eq(rpcCalls(h, "ledger:forget").length, 1);
  eq(h.toasts.filter((t) => t.includes("已撤回")).length, 1);
});

test("Wave6B R2 P1-4/Extra1: add-rule refused while a manual ask is busy, draft survives", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("analyze")) return gate.promise.then(() => defaultRpc(a, p));
    if (a.endsWith("brief:promote")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: "# x" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  const inp = bubble(h).querySelector('[data-steward-rule-input="true"]'); ok(inp, "rule input present");
  inp.value = "分析忙时草稿"; bubble(h).dispatch("input", { target: inp });
  setBubbleInput(h, "看看进度"); bubbleAction(h, "bubble-ask"); await sleep(40);
  eq(rpcCalls(h, "analyze").length, 1);
  bubbleAction(h, "steward-add-rule"); await sleep(60);
  eq(rpcCalls(h, "brief:promote").length, 0);
  gate.resolve(); await sleep(180);
  const inp2 = bubble(h).querySelector('[data-steward-rule-input="true"]');
  eq(inp2?.value, "分析忙时草稿");
});

test("Wave6B R2 Extra1: stale dismiss response cannot overwrite a newer brief write", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("brief:get")) return { ok: true, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    if (a.endsWith("brief:refresh")) return { ok: true, brief: W6B_BRIEF_NEW, markdown: "# 六B交接" };
    if (a.endsWith("brief:dismiss")) return gate.promise.then(() => ({ ok: true, brief: BRIEF, markdown: BRIEF_MARKDOWN }));
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-dismiss-rule"); await sleep(40);
  eq(rpcCalls(h, "brief:dismiss").length, 1);
  bubbleAction(h, "bubble-handoff"); await sleep(180);
  includes(bubble(h).innerHTML, "六B新沉淀红线");
  gate.resolve(); await sleep(200);
  includes(bubble(h).innerHTML, "六B新沉淀红线");
});

test("Wave6B R2 P1-5: evidence opens inside steward view and buttons re-enable afterwards", async () => {
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [W6B_CLAIM_A] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "evidence"); await sleep(180);
  includes(bubble(h).innerHTML, "原话");
  const pin = bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]'); ok(pin, "pin button present");
  eq(pin.disabled, false);
});

test("Wave6B R2 Extra2: remote pin toasts say confirmed in this remote session", async () => {
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    if (a.endsWith("ledger:confirm")) return { ok: true, revision: 9, brief: W6B_BRIEF_NEW, markdown: "# x" };
    return defaultRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  h.hooks.readRemoteProjection = () => fakeRemotePayload();
  switchContext(h, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep(80);
  openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-pin-claim"); await sleep(180);
  ok(h.toasts.some((t) => t.includes("已在当前远端会话确认")), "remote pin toast");
  ok(!h.toasts.some((t) => t.includes("跨会话生效")), "no cross-chat claim on remote");
  bubbleAction(h, "steward-pin-all"); await sleep(220);
  ok(h.toasts.some((t) => t.includes("已在当前远端会话确认 1 条")), "remote pin-all toast");
});

test("Wave6B R2 Extra3: inline strip truncates by code point, never splits a surrogate pair", async () => {
  const uni = { ...W6B_CLAIM_A, id: "w6u", text: "红线" + "😀".repeat(40) };
  const h = await mounted((a, p) => a.endsWith("ledger:list") ? { ok: true, revision: 5, claims: [uni] } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  setBubbleInput(h, "绝不推倒老库"); bubbleAction(h, "bubble-ask"); await sleep(140);
  const m = bubble(h).innerHTML.match(/已自动记下：「([\s\S]*?)」/); ok(m, "strip text present");
  const inner = m[1].replace(/…$/, "");
  eq(Array.from(inner).length, 36);
  ok(!/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(inner), "no lone surrogates");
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
  if (p.threadId === "t1" && a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A, W6B_CLAIM_B] };
  if (p.threadId === "t1" && a.endsWith("brief:get")) {
    return { ok: true, brief: { ...BRIEF, confirmedRules: [{ ...BRIEF.confirmedRules[0], id: "r1" }] }, markdown: BRIEF_MARKDOWN };
  }
  return defaultRpc(a, p);
}

const w6bWrites = h => h.calls.filter(c => /^companion:(ledger:(confirm|forget)|brief:(promote|dismiss))$/.test(c.action));
for (const [view, action] of [
  ["steward", "forget-claim"], ["steward", "pin-claim"], ["steward", "pin-all"],
  ["steward", "dismiss-rule"], ["steward", "add-rule"], ["inline", "forget-claim"],
  ["remote", "pin-claim"], ["remote", "dismiss-rule"], ["remote", "add-rule"],
]) {
  test(`Wave6B R3: stale ${view} ${action} refuses every write and reloads the live thread before route`, async () => {
    const h = await mounted(w6bScopeRpc);
    h.mountComposer(); openBubble(h); await sleep();
    if (view === "inline") {
      setBubbleInput(h, "绝不推倒老库"); bubbleAction(h, "bubble-ask"); await sleep(80);
      includes(bubble(h).innerHTML, "t3-comp-mem-strip");
    } else {
      bubbleAction(h, "view-steward"); await sleep();
      includes(bubble(h).innerHTML, 'data-rule-id="r1"');
    }
    includes(bubble(h).innerHTML, 'data-claim-id="w6a"');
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
  includes(bubble(h).innerHTML, 'data-claim-id="w6a"');
  bubbleAction(h, "steward-pin-claim"); await sleep(40);
  deep(w6bWrites(h), []);
  ok(rpcCalls(h, "ledger:list").some(p => p.threadId === "t-other"));
});

test("Wave6B R3: unrecognized claim and rule ids never write within a matching scope", async () => {
  const h = await mounted(w6bScopeRpc);
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  for (const action of ["pin-claim", "forget-claim", "dismiss-rule"]) {
    const target = bubble(h).querySelector(`[data-bubble-action="steward-${action}"]`);
    target.setAttribute(action === "dismiss-rule" ? "data-rule-id" : "data-claim-id", "unknown");
    bubble(h).dispatch("click", { target }); await sleep();
    deep(w6bWrites(h), []);
  }
});

test("Wave6B R3: switching mid-confirm stops REVISION_CONFLICT retry and remaining pins", async () => {
  const gate = deferred();
  const h = await mounted((a, p) => a.endsWith("ledger:confirm") ? gate.promise : w6bScopeRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-pin-all"); await sleep();
  const [first] = rpcCalls(h, "ledger:confirm");
  deep([first.threadId, first.id, first.baseRevision], ["t1", "w6a", 5]);
  w6bMoveSilently(h); gate.resolve({ ok: false, code: "REVISION_CONFLICT" }); await sleep(40);
  eq(w6bWrites(h).length, 1);
  ok(!h.toasts.some(t => t.includes("全部沉淀")));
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
  eq(rpcCalls(h, "brief:promote").length, 1);
});

test("Wave6B R3: confirm retry requires claim membership after conflict refresh", async () => {
  let conflict = false;
  const h = await mounted((a, p) => {
    if (a.endsWith("ledger:confirm")) { conflict = true; return { ok: false, code: "REVISION_CONFLICT" }; }
    if (a.endsWith("ledger:list") && conflict) return { ok: true, revision: 6, claims: [] };
    return w6bScopeRpc(a, p);
  });
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-pin-claim"); await sleep(40);
  eq(rpcCalls(h, "ledger:list").length, 2);
  eq(w6bWrites(h).length, 1);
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
  bubbleAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-sidechat")); ok(!root.classList.contains("is-floating"));
  bubbleAction(h, "toggle-dock"); await sleep();
  ok(root.classList.contains("is-floating")); ok(!root.classList.contains("is-sidechat"));
  h.instance.dispose();
});

test("Wave7B-2: CEO plain language, no Git jargon, single plain draft filled", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  includes(bubble(h).innerHTML, "技术总监 · 随时汇报", "老板好，今天先看哪块？",
    "我是你的技术总裁。随时问我团队在忙啥、有没有跑偏，或直接说说你的新想法",
    "✦ 团队现在忙到哪一步了？有没有跑偏",
    "☰ 帮我核对一下：刚才有没有漏掉什么",
    "↺ 盘点项目进度，给我下一步建议");
  bubbleAction(h, "toggle-quick-settings"); await sleep();
  includes(bubble(h).innerHTML, "<span>自动盯进度</span>", "<span>每20轮自动复盘项目</span>",
    "<span>智能大脑</span>", "<span>模型版本</span>", "<span>思考深度</span>", "更多安全与规则设置 →");
  excludes(bubble(h).innerHTML, "自动监工", "自动请外援", "高级脱敏与外援阈值");
  bubbleAction(h, "toggle-quick-settings"); await sleep();
  bubbleAction(h, "view-steward"); await sleep();
  includes(bubble(h).innerHTML, "项目总管待命中", "当前有 3 处改动待验收", "计划推进：已完成 2/5 步", "已自动核对 0 轮");
  excludes(bubble(h).innerHTML, "分支：", "提交：", "feat/x", "abc123");
  h.instance.dispose();

  const h2 = await mounted((a, p) => a.endsWith(":analyze")
    ? { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差自测", refs: [], primary_action: { draft_prompt: W7B_DUAL_DRAFT } }, revision: 3, rounds: 1 }
    : defaultRpc(a, p));
  const comp = h2.mountComposer(); openBubble(h2); await sleep();
  setBubbleInput(h2, "帮我看看小窗");
  bubbleAction(h2, "bubble-ask"); await sleep(60);
  const html = bubble(h2).innerHTML;
  includes(html, "一键填入：让小窗默认靠右停好", "让小窗默认靠右停好");
  excludes(html, "【大白话目标（可直接改）】", "【给主 AI 的工程细节】", "展开给执行 AI 看的技术明细", "工程细节XYZ", '<details class="t3-comp-details">');
  primary(h2); await sleep();
  eq(comp.calls.dispatch.at(-1).text, "让小窗默认靠右停好", "fill must insert only the plain draft");
  excludes(h2.copied.join("\n"), "工程细节XYZ", "【给主 AI 的工程细节】");
  h2.instance.dispose();
});

test("Wave7B-3: persisted thread history restores on open, fill + clear, silent switch never clears", async () => {
  const h = await mounted(w7bChatRpc);
  const comp = h.mountComposer(); openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "第一句历史问题", "历史答复一", 'data-bubble-action="chat-clear"', "🗑 新开一聊", "t3-comp-chat-time");
  excludes(bubble(h).innerHTML, "老板好，今天先看哪块？");
  eq(rpcCalls(h, "chat:history")[0].limit, 40);
  const fillBtn = bubble(h).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn); eq(fillBtn.getAttribute("data-turn-index"), "1");
  bubble(h).dispatch("click", { target: fillBtn }); await sleep(60);
  eq(comp.calls.dispatch.at(-1).text, "把报表导出来", "history fill must insert only the plain draft");
  includes(bubble(h).innerHTML, "把报表导出来");
  excludes(bubble(h).innerHTML, "明细ABC", '<details class="t3-comp-details">');
  local(h, "t2"); await sleep(60);
  openBubble(h); await sleep(60);
  includes(bubble(h).innerHTML, "新线程历史问题", "新线程历史答复");
  excludes(bubble(h).innerHTML, "第一句历史问题");
  bubbleAction(h, "chat-clear"); await sleep(60);
  eq(rpcCalls(h, "chat:clear").length, 1); eq(rpcCalls(h, "chat:clear")[0].threadId, "t2");
  includes(bubble(h).innerHTML, "老板好，今天先看哪块？");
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
  includes(bubble(h).innerHTML, "📜 项目近期沟通记录", 'data-bubble-action="steward-load-project-chat"', "查看历史沟通记录");
  excludes(bubble(h).innerHTML, "新线程历史答复");
  bubbleAction(h, "steward-load-project-chat"); await sleep(60);
  ok(rpcCalls(h, "chat:history").some(p => p.allThreads === true && p.limit === 30), "project load must request allThreads limit 30");
  includes(bubble(h).innerHTML, "第一句历史问题", "新线程历史问题", "新线程历史答复");
  h.instance.dispose();

  const hr = await mounted(w7bChatRpc);
  hr.hooks.readRemoteProjection = () => fakeRemotePayload();
  switchContext(hr, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep(80);
  hr.mountComposer(); openBubble(hr); await sleep(60);
  bubbleAction(hr, "view-steward"); await sleep();
  excludes(bubble(hr).innerHTML, "查看历史沟通记录", "📜 项目近期沟通记录");
  eq(bubble(hr).querySelector('[data-bubble-action="steward-load-project-chat"]'), null);
  ok(rpcCalls(hr, "chat:history").every(p => p.allThreads !== true), "remote must never call allThreads history");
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
  primary(h); await sleep(60);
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
    if (a.endsWith("thread:state")) { await sleep(5); return { supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false }; }
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "托管答复", refs: [], primary_action: { draft_prompt: "托管草稿请发送" } }, revision: 3, rounds: 1 };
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
  for (let i = 0; i < 25; i++) { if (bubble(h).innerHTML.includes("立即暂停托管")) return; await sleep(100); }
  ok(false, "autopilot countdown bar never appeared");
}

test("Wave7B R2 P1-05: history-fill and chat-clear cancel pending autopilot (0 auto-send)", { timeout: 30000 }, async () => {
  const a = await w7bR2AutopilotHarness();
  await w7bR2WaitAutopilot(a.h);
  const fillBtn = bubble(a.h).querySelector('[data-bubble-action="history-fill-draft"]');
  ok(fillBtn, "history fill button must exist during autopilot countdown");
  bubble(a.h).dispatch("click", { target: fillBtn }); await sleep(150);
  excludes(bubble(a.h).innerHTML, "立即暂停托管");
  await sleep(3600);
  eq(a.clicks.send, 0, "history fill must cancel the pending autopilot send");
  a.h.instance.dispose();

  const b = await w7bR2AutopilotHarness();
  await w7bR2WaitAutopilot(b.h);
  bubbleAction(b.h, "chat-clear"); await sleep(150);
  excludes(bubble(b.h).innerHTML, "立即暂停托管");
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
  openBubble(h); await w7bR3Flush();
  ok(rpcCalls(h, "chat:history").some(p => p.threadId === "t2" && !p.allThreads));
  includes(bubble(h).innerHTML, "新线程历史问题", "新线程历史答复");
  a.resolve(w7bR2Rpc("companion:analyze", {})); await w7bR3Flush();
  includes(bubble(h).innerHTML, "新线程历史答复");
  excludes(bubble(h).innerHTML, "历史答复一", W7B_R2_B_FINAL.text);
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
      openBubble(h); await w7bR3Flush();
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
  bubbleAction(h, "evidence"); await sleep(180);
  includes(bubble(h).innerHTML, "原话", "在这里");
  bubbleAction(h, "view-chat"); await sleep();
  excludes(bubble(h).innerHTML, "在这里");
  includes(bubble(h).innerHTML, "老板好，今天先看哪块？", 'data-bubble-action="starter-progress"', 'data-bubble-action="starter-check"', 'data-bubble-action="starter-next"');
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "evidence"); await sleep(180);
  includes(bubble(h).innerHTML, "在这里");
  bubbleAction(h, "toggle-memory-book"); await sleep();
  excludes(bubble(h).innerHTML, "在这里");
  includes(bubble(h).innerHTML, "老板好，今天先看哪块？", 'data-bubble-action="starter-progress"', 'data-bubble-action="starter-check"', 'data-bubble-action="starter-next"');
  h.instance.dispose();
});

test("Wave8: steward writes preempt hanging automatic analyze (cancel before write); automatic advisor is never cancelled", { timeout: 30000 }, async () => {
  const waitFor = async (fn) => { for (let i = 0; i < 50; i++) { if (fn()) return true; await sleep(20); } return fn(); };
  const mkAnalyzeHanging = async (withClaim) => {
    const analyzeGate = deferred(), cancelGate = deferred();
    const h = await mounted(async (a, p) => {
      if (a.endsWith("thread:state")) return candidate(10);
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
    const cancelBefore = rpcCalls(h, "cancel").length, confirmBefore = rpcCalls(h, "ledger:confirm").length;
    bubbleAction(h, "steward-pin-claim"); await sleep(60);
    eq(rpcCalls(h, "cancel").length, cancelBefore + 1, "pin must first cancel hanging auto analyze");
    eq(rpcCalls(h, "ledger:confirm").length, confirmBefore, "ledger:confirm must wait for the cancel barrier");
    cancelGate.resolve(); await sleep(200);
    eq(rpcCalls(h, "ledger:confirm").length, confirmBefore + 1, "pin must confirm after cancel completes");
    const actions = h.calls.map((c) => c.action);
    ok(actions.lastIndexOf("companion:cancel") < actions.lastIndexOf("companion:ledger:confirm"), "order must be cancel -> ledger:confirm");
    excludes(bubble(h).innerHTML, "小助手暂时连不上", "小助手思考超时了");
    analyzeGate.resolve(); await sleep(30); h.instance.dispose();
  }
  {
    const hint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20, threadTurns: 5, projectTurns: 12, projectSessions: 3 };
    const advisorGate = deferred();
    const h = await mounted(async (a, p) => {
      if (a.endsWith("thread:state")) return { ...defaultRpc(a, p), supervising: true, advisorHint: hint, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 3600_000 };
      if (a.endsWith("advisor:run") && p.automatic) await advisorGate.promise;
      return w7bChatRpc(a, p);
    });
    ok(await waitFor(() => rpcCalls(h, "advisor:run").some((p) => p.automatic === true)), "automatic advisor must be hanging");
    h.mountComposer(); openBubble(h); await sleep(30);
    const cancelBefore = rpcCalls(h, "cancel").length;
    bubbleAction(h, "chat-clear"); await sleep(150);
    eq(rpcCalls(h, "cancel").length, cancelBefore, "chat-clear must never cancel the decoupled automatic advisor");
    eq(rpcCalls(h, "chat:clear").length, 1, "chat-clear must still succeed while the advisor runs");
    excludes(bubble(h).innerHTML, "小助手暂时连不上", "小助手思考超时了");
    advisorGate.resolve(); await sleep(30); h.instance.dispose();
  }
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
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: seq, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze") && p.automatic) { autoAnalyzes += 1; if (autoAnalyzes >= 2) await analyzeGate.promise; }
    if (a.endsWith(":cancel")) await cancelGate.promise;
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "托管答复", refs: [], primary_action: { draft_prompt: "托管草稿请发送" } }, revision: 3, rounds: 1 };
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
  ok(await waitFor(() => bubble(h).innerHTML.includes("立即暂停托管")), "autopilot countdown must be pending");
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
  bubbleAction(h, "evidence");
  for (let i = 0; i < 50 && rpcCalls(h, "evidence:read").length === 0; i++) await sleep(20);
  eq(rpcCalls(h, "evidence:read").length, 1, "evidence read must be in flight");
  bubbleAction(h, "view-chat"); await sleep();
  includes(bubble(h).innerHTML, "老板好，今天先看哪块？");
  evidenceGate.resolve(); await sleep(180);
  includes(bubble(h).innerHTML, "老板好，今天先看哪块？", 'data-bubble-action="starter-progress"');
  excludes(bubble(h).innerHTML, "在这里");
  bubbleAction(h, "view-steward"); await sleep();
  const pinBtn = bubble(h).querySelector('[data-bubble-action="steward-pin-claim"]');
  ok(pinBtn && pinBtn.getAttribute("disabled") === null, "evidence busy must be released after the late return");
  bubbleAction(h, "evidence"); await sleep(180);
  includes(bubble(h).innerHTML, "原话", "在这里");
  h.instance.dispose();
});

test("Wave8 R2 P2: preempted auto analyze late DEADLINE_EXCEEDED stays silent after pin success", { timeout: 30000 }, async () => {
  const waitFor = async (fn) => { for (let i = 0; i < 100; i++) { if (fn()) return true; await sleep(20); } return fn(); };
  const analyzeGate = deferred(), cancelGate = deferred();
  const h = await mounted(async (a, p) => {
    if (a.endsWith("thread:state")) return candidate(10);
    if (a.endsWith(":analyze") && p.automatic) { await analyzeGate.promise; return { ok: false, code: "DEADLINE_EXCEEDED", error: "raw-timeout" }; }
    if (a.endsWith(":cancel")) await cancelGate.promise;
    if (a.endsWith("ledger:list")) return { ok: true, revision: 5, claims: [W6B_CLAIM_A] };
    return w7bChatRpc(a, p);
  });
  ok(await waitFor(() => rpcCalls(h, "analyze").some((p) => p.automatic === true)), "automatic analyze must be hanging");
  h.mountComposer(); openBubble(h); await sleep(30);
  bubbleAction(h, "view-steward"); await sleep();
  bubbleAction(h, "steward-pin-claim"); await sleep(60);
  cancelGate.resolve();
  ok(await waitFor(() => h.toasts.some((t) => t.includes("已钉进项目"))), "pin must succeed after cancel");
  analyzeGate.resolve(); await sleep(180);
  excludes(bubble(h).innerHTML, "小助手思考超时了", "小助手暂时连不上", "raw-timeout");
  ok(h.toasts.some((t) => t.includes("已钉进项目")), "late error must not overwrite pin success");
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
  eq(ghost.textContent, "帮我把小窗调到右边   ⇥ Tab");
  excludes(ghost.textContent, "大白话目标", "工程细节", "styles.ts");
  eq(ctrl.currentText(), "帮我把小窗调到右边", "Tab buffer must contain only the plain draft");
  m.editorEl.dispatch("keydown", { key: "Tab", target: m.editorEl, preventDefault() {}, stopImmediatePropagation() {} });
  deep(fills, ["帮我把小窗调到右边"], "Tab must fill only the plain draft, never the tech segment");
  eq(h.document.getElementById("t3-hud-prompt-ghost"), null);
  eq(ctrl.show("纯单段预测词", { sequence: 52 }), true);
  eq(h.document.getElementById("t3-hud-prompt-ghost").textContent, "纯单段预测词   ⇥ Tab");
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
  eq(ctrl.show("t2 切回第五序", { sequence: 5, scopeKey: "t2" }), false);
  ctrl.reset();
  eq(ctrl.show("reset 后 t1 第五序", { sequence: 5, scopeKey: "t1" }), false, "reset must keep scoped dismissals");
  eq(ctrl.show("无作用域第五序", { sequence: 5 }), true, "legacy no-scopeKey dismissal is a separate key");
  key("Tab");
  ctrl.reset();
  eq(ctrl.show("legacy reset 后", { sequence: 5 }), false, "reset must keep legacy dismissals too");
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
  eq(ctrl.dismiss, undefined, "dismiss() must be deleted");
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
  eq(ghost().textContent, "MANUAL_A   ⇥ Tab");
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
  eq(ghost() && ghost().textContent, "HIDDEN_OK   ⇥ Tab", "still-valid pending ghost must pop on visible");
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
  eq(p.ghost(), "SEED_DRAFT   ⇥ Tab");
  const clears = [
    ["no-draft insufficient", "verdict", "fix_gap", null, "insufficient_evidence"],
    ["ready_to_close no-draft", "verdict", "ready_to_close", null, "complete"],
    ["waiting_user", "verdict", "propose_next_scope", "WAIT_DRAFT", "waiting_user"],
    ["ask_decision", "verdict", "ask_decision", "ASK_DRAFT", "complete"],
    ["translate_question", "translate_question", "propose_next_scope", "TRANS_DRAFT", "missing_items"],
  ];
  for (const [name, mode, decision, draft, verdict] of clears) {
    eq(p.ghost(), "SEED_DRAFT   ⇥ Tab", name + " setup ghost");
    await p.analyze(mode, false, decision, draft, verdict);
    eq(p.ghost(), undefined, name + " must clear the old ghost immediately");
    await p.refresh();
    p.assertNoTab();
    await p.analyze("director", false, "fix_gap", W7B_DUAL_DRAFT, "missing_items");
    eq(p.ghost(), "让小窗默认靠右停好   ⇥ Tab", name + " manual new question must pop plain ghost at same sequence");
    wave10Key(p.m, "Escape");
    eq(p.ghost(), undefined);
    await p.analyze("director", false, "fix_gap", "SEED_DRAFT", "missing_items");
    eq(p.ghost(), "SEED_DRAFT   ⇥ Tab", name + " next manual must pop again (no deadlock)");
    const before = p.writes().length;
    wave10Key(p.m, "Tab");
    eq(p.writes().length, before + 1, name + " Tab must fill the reseeded manual draft");
    eq(p.writes().at(-1), "SEED_DRAFT");
    await p.analyze("director", false, "fix_gap", "SEED_DRAFT", "missing_items");
    eq(p.ghost(), "SEED_DRAFT   ⇥ Tab", name + " reseed for next clear case");
  }
});

test("Wave10-6: automatic Esc blocks automatic same-sequence reshow but manual same-sequence still pops", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "SEED_W10", "missing_items");
  eq(p.ghost(), "SEED_W10   ⇥ Tab");
  await p.analyze("director", true, "propose_next_scope", "AUTO_W10");
  eq(p.ghost(), "AUTO_W10   ⇥ Tab");
  wave10Key(p.m, "Escape");
  eq(p.ghost(), undefined);
  await p.analyze("director", true, "propose_next_scope", "AUTO_W10_AGAIN");
  eq(p.ghost(), undefined, "automatic same sequence must not reshow after Esc");
  await p.refresh();
  eq(p.ghost(), undefined, "refresh must not revive the Esc-dismissed automatic ghost");
  await p.analyze("director", false, "fix_gap", "MANUAL_W10", "missing_items");
  eq(p.ghost(), "MANUAL_W10   ⇥ Tab", "manual same sequence must pop despite Esc");
  wave10Key(p.m, "Tab");
  eq(p.writes().at(-1), "MANUAL_W10");
});

test("Wave10-7: silent local/remote switch Tab writes nothing; toggleMute clears live ghost at once", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "SILENT_SEED", "missing_items");
  eq(p.ghost(), "SILENT_SEED   ⇥ Tab");
  w6bMoveSilently(p.h);
  wave10Key(p.m, "Tab");
  deep(p.writes(), [], "Tab after silent local switch must write nothing");
  eq(p.ghost(), undefined);

  const p2 = await wave10Mount(t);
  await p2.analyze("director", false, "fix_gap", "SILENT_SEED_R", "missing_items");
  eq(p2.ghost(), "SILENT_SEED_R   ⇥ Tab");
  w6bMoveSilently(p2.h, true);
  wave10Key(p2.m, "Tab");
  deep(p2.writes(), [], "Tab after silent remote switch must write nothing");
  eq(p2.ghost(), undefined);

  const p3 = await wave10Mount(t);
  await p3.analyze("director", false, "fix_gap", "MUTE_SEED", "missing_items");
  eq(p3.ghost(), "MUTE_SEED   ⇥ Tab");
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
    eq(p.ghost(), "AUTO_LIVE_W10   ⇥ Tab");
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
  eq(p.ghost(), "MANUAL_RUNNING_W10   ⇥ Tab", "manual ghost must pop while the main thread is running");
  await p.refresh(undefined, "running");
  eq(p.ghost(), "MANUAL_RUNNING_W10   ⇥ Tab", "running refresh must keep the manual ghost");
  await p.refresh(11);
  eq(p.ghost(), "MANUAL_RUNNING_W10   ⇥ Tab", "sequence advance must keep the manual ghost");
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
    eq(p.ghost(), "MANUAL_LIVE_W10   ⇥ Tab");
    if (signal === "muted") { p.setMuted(true); await p.refresh(); }
    else await p.refresh(undefined, signal);
    eq(p.ghost(), undefined, signal + " reload must clear the manual ghost via revalidate");
    p.assertNoTab();
  });
}

test("Wave10-8c manual: silent thread switch clears the manual ghost on Tab", async t => {
  const p = await wave10Mount(t);
  await p.analyze("director", false, "fix_gap", "MANUAL_SILENT_W10", "missing_items");
  eq(p.ghost(), "MANUAL_SILENT_W10   ⇥ Tab");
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
  const h = await mounted((a, p) => a.endsWith("brief:refresh") ? { ok: true, brief: BRIEF, markdown } : defaultRpc(a, p));
  const comp = h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h, "bubble-handoff"); await sleep(80);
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
  eq(hp.document.getElementById("t3-hud-prompt-ghost").textContent, "纯单段草稿XYZ   ⇥ Tab");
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
  bubbleAction(ha, "quick-advisor"); await sleep(80);
  excludes(bubble(ha).innerHTML, "工程细节XYZ", "【给主 AI 的工程细节】", '<details class="t3-comp-details">');
  primary(ha); await sleep(80);
  eq(compA.calls.dispatch.at(-1).text, "让小窗默认靠右停好", "advisor primary must fill only the plain draft");
  ha.instance.dispose(); compA.shell.remove();
});

// Wave 10 R2: handoff verbatim passthrough to bubble preview and primary refills.
test("Wave10 R2-1: handoff with legacy dual separators stays verbatim through preview and primary, then resets", async () => {
  const markdown = "# 项目交接单\n【大白话目标（可直接改）】把报表导出来\n【给主 AI 的工程细节】\n交接单后半段RAW_KEEP\n- 收尾行";
  const h = await mounted((a) => {
    if (a.endsWith("brief:refresh")) return { ok: true, brief: BRIEF, markdown };
    if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "普通答复", refs: [], primary_action: { draft_prompt: W7B_DUAL_DRAFT } }, revision: 3, rounds: 1 };
    return defaultRpc(a, {});
  });
  const comp = h.mountComposer({ editorOpts: { text: "主框已有字XXX" } });
  openBubble(h); await sleep();
  bubbleAction(h, "bubble-handoff"); await sleep(80);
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
  primary(h); await sleep(80);
  eq(comp.calls.dispatch.at(-1)?.text, "让小窗默认靠右停好", "after a normal draft, primary must strip the tech segment again (isHandoff reset)");
  eq(h.copied.length, copiedBefore, "successful plain fill must not copy");
  h.instance.dispose(); comp.shell.remove();
});

test("Wave10 R2-2: handoff starting with the tech heading stays verbatim in preview and primary", async () => {
  const markdown = "【给主 AI 的工程细节】\n交接单开头RAW_KEEP2\n- 第二行";
  const h = await mounted((a) => a.endsWith("brief:refresh") ? { ok: true, brief: BRIEF, markdown } : defaultRpc(a, {}));
  const comp = h.mountComposer({ editorOpts: { text: "主框已有字YYY" } });
  openBubble(h); await sleep();
  bubbleAction(h, "bubble-handoff"); await sleep(80);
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
  eq(p.ghost(), "帮我把这些改动推送到 GitHub   ⇥ Tab", "automatic ready_to_close draft must pop the silent Tab ghost at once");
  deep(p.writes(), [], "automatic ready_to_close must not fill before Tab");
  eq(clicks.send, 0, "automatic ready_to_close must never click send");
  wave10Key(p.m, "Tab");
  deep(p.writes(), ["帮我把这些改动推送到 GitHub"], "Tab must fill the full ready_to_close draft");
  eq(clicks.send, 0, "Tab fill must never auto-send");
});

test("Wave11B-2: automatic ready_to_close with draft under L2 hard-stops, toasts, never sends, shows no ghost", async () => {
  const h = createHarness({ rpcHandler: async (a, p) => {
    if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 60_000 };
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

test("Wave11B-3: supervision retries a running->completed edge at 1200ms (max 3), cancels on dispose/epoch switch", async () => {
  const source = uiSource.replace(/\bdispose:\s*disposePlugin\b/, "$&,supervision");
  ok(source !== uiSource, "test exposure of the supervision controller failed");
  async function mountSup() {
    const timers = new Map(); let timerSeq = 0;
    let syncState = "running";
    const h = makeHarness(dom, sandbox => vm.runInNewContext(source, sandbox, { filename: "ui.js" }), {
      rpcHandler: async (a, p) => {
        if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: syncState, changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false, lastMessageAtMs: Date.now() - 1000 };
        if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差收尾", refs: [], primary_action: { draft_prompt: "请收尾" } }, revision: 3, rounds: 1 };
        return defaultRpc(a, p);
      },
    });
    h.ctx.later = (fn, delay) => { const id = ++timerSeq; timers.set(id, { fn, delay }); return id; };
    h.ctx.cancelTimer = (id) => { timers.delete(id); };
    const m = h.mountComposer();
    const instance = await mountPlugin(h);
    await sleep(30);
    return {
      h, m, instance, sup: instance.supervision, timers,
      setSyncState(v) { syncState = v; },
      edge: () => [...timers.values()].filter((t) => t.delay === 1200),
      async fireEdge() {
        const entry = [...timers.entries()].find(([, t]) => t.delay === 1200);
        ok(entry, "expected a pending 1200ms edge-retry timer");
        timers.delete(entry[0]); entry[1].fn(); await sleep(50);
      },
    };
  }

  // Success path: pending edge + running registers one 1200ms retry; firing it into
  // candidate_done refreshes and runs the automatic director exactly once.
  const a = await mountSup();
  ok(a.sup && typeof a.sup.onTaskRuntime === "function" && typeof a.sup.maybeRun === "function", "expected the exposed supervision controller");
  eq(rpcCalls(a.h, "analyze").filter((p) => p.automatic).length, 0, "initial running sync must not analyze");
  a.sup.onTaskRuntime(true);
  eq(a.sup.onTaskRuntime(false), true, "true->false must be a task-runtime edge");
  await a.sup.maybeRun();
  eq(a.edge().length, 1, "running edge must register exactly one 1200ms retry");
  eq(rpcCalls(a.h, "analyze").length, 0, "running edge must not analyze before the retry fires");
  a.setSyncState("candidate_done");
  await a.fireEdge();
  await sleep(30);
  deep(rpcCalls(a.h, "analyze").filter((p) => p.automatic).map((p) => [p.mode, p.automatic]), [["director", true]], "retry refresh into candidate_done must run automatic director once");
  eq(a.edge().length, 0, "consumed edge must leave no pending retry");
  a.instance.dispose(); a.m.shell.remove();

  // Always running: at most 3 quick retries, then stop (15s fallback only).
  const b = await mountSup();
  b.sup.onTaskRuntime(true); b.sup.onTaskRuntime(false);
  await b.sup.maybeRun();
  eq(b.edge().length, 1, "always-running edge must arm the first retry");
  for (let i = 0; i < 3; i++) await b.fireEdge();
  eq(b.edge().length, 0, "always-running edge must stop after 3 quick retries");
  eq(rpcCalls(b.h, "analyze").filter((p) => p.automatic).length, 0, "always-running edge must never analyze");
  await b.sup.maybeRun();
  eq(b.edge().length, 0, "exhausted edge retries must not re-arm without a new task-runtime edge");
  b.instance.dispose(); b.m.shell.remove();

  // Dispose cancels a pending retry immediately.
  const c = await mountSup();
  c.sup.onTaskRuntime(true); c.sup.onTaskRuntime(false);
  await c.sup.maybeRun();
  eq(c.edge().length, 1, "dispose case must arm a pending retry first");
  c.instance.dispose();
  eq(c.edge().length, 0, "dispose must cancel the pending edge retry");
  c.m.shell.remove();

  // Epoch (thread) switch cancels a pending retry immediately.
  const d = await mountSup();
  d.sup.onTaskRuntime(true); d.sup.onTaskRuntime(false);
  await d.sup.maybeRun();
  eq(d.edge().length, 1, "epoch-switch case must arm a pending retry first");
  local(d.h, "t2");
  await sleep(80);
  eq(d.edge().length, 0, "epoch switch must cancel the pending edge retry");
  d.instance.dispose(); d.m.shell.remove();
});

// ---- Wave 11B R2 (P1-04): hidden edge-retry recheck + single-edge cap 3 + L1/L2 round budget ----
const uiSourceSupR2 = uiSource.replace(/\bdispose:\s*disposePlugin\b/, "$&,supervision");
async function mountSupR2({ rounds = 0 } = {}) {
  ok(uiSourceSupR2 !== uiSource, "test exposure of the supervision controller failed");
  const timers = new Map(); let timerSeq = 0; let arms = 0;
  let syncState = "running";
  const h = makeHarness(dom, sandbox => vm.runInNewContext(uiSourceSupR2, sandbox, { filename: "ui.js" }), {
    rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: false, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: syncState, changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds, muted: false, lastMessageAtMs: Date.now() - 1000 };
      if (a.endsWith(":analyze")) return { ok: true, analysis: { type: "Final", verdict: "missing_items", text: "还差收尾", refs: [], primary_action: { draft_prompt: "请收尾" } }, revision: 3, rounds: rounds + 1 };
      return defaultRpc(a, p);
    },
  });
  h.ctx.later = (fn, delay) => { const id = ++timerSeq; timers.set(id, { fn, delay }); if (delay === 1200) arms++; return id; };
  h.ctx.cancelTimer = (id) => { timers.delete(id); };
  const m = h.mountComposer();
  const instance = await mountPlugin(h);
  await sleep(30);
  return {
    h, m, instance, sup: instance.supervision,
    arms: () => arms,
    setSyncState(v) { syncState = v; },
    edge: () => [...timers.values()].filter((t) => t.delay === 1200),
    async fireEdge() {
      const entry = [...timers.entries()].find(([, t]) => t.delay === 1200);
      ok(entry, "expected a pending 1200ms edge-retry timer");
      timers.delete(entry[0]); entry[1].fn(); await sleep(50);
    },
    async fireFallback() {
      const entry = [...timers.entries()].find(([, t]) => t.delay === 15000);
      ok(entry, "expected a pending 15000ms fallback timer");
      timers.delete(entry[0]); entry[1].fn(); await sleep(50);
    },
  };
}

test("Wave11B R2-1: edge-retry timer rechecks document.hidden and never refreshes or analyzes in background", async () => {
  const a = await mountSupR2();
  ok(a.sup && typeof a.sup.onTaskRuntime === "function" && typeof a.sup.maybeRun === "function", "expected the exposed supervision controller");
  a.sup.onTaskRuntime(true);
  eq(a.sup.onTaskRuntime(false), true, "true->false must be a task-runtime edge");
  await a.sup.maybeRun();
  eq(a.edge().length, 1, "foreground running edge must arm one 1200ms retry");
  const refreshBefore = rpcCalls(a.h, "thread:state").length;
  const analyzeBefore = rpcCalls(a.h, "analyze").filter((p) => p.automatic).length;
  a.h.document.hidden = true;
  a.setSyncState("candidate_done");
  await a.fireEdge();
  await sleep(30);
  eq(rpcCalls(a.h, "thread:state").length - refreshBefore, 0, "hidden edge-retry callback must not refresh");
  eq(rpcCalls(a.h, "analyze").filter((p) => p.automatic).length - analyzeBefore, 0, "hidden edge-retry callback must not auto-analyze");
  a.h.document.hidden = false;
  a.instance.dispose(); a.m.shell.remove();
});

test("Wave11B R2-2: single edge caps at 3 retries across interrupted->running; only a new edge re-arms", async () => {
  const b = await mountSupR2();
  ok(b.sup && typeof b.sup.onTaskRuntime === "function" && typeof b.sup.maybeRun === "function", "expected the exposed supervision controller");
  b.sup.onTaskRuntime(true);
  eq(b.sup.onTaskRuntime(false), true, "true->false must be a task-runtime edge");
  await b.sup.maybeRun();
  eq(b.edge().length, 1, "single edge must arm the first retry");
  eq(b.arms(), 1, "single edge must start with one armed retry");
  for (let i = 0; i < 3; i++) await b.fireEdge();
  eq(b.arms(), 3, "single edge must cap at exactly 3 armed retries while running");
  eq(b.edge().length, 0, "exhausted edge must leave no pending retry");
  b.setSyncState("interrupted");
  await b.fireFallback();
  b.setSyncState("running");
  await b.fireFallback();
  await sleep(30);
  eq(b.arms(), 3, "interrupted detour must not refund the single-edge retry budget");
  eq(b.edge().length, 0, "interrupted detour must not re-arm a retry without a new edge");
  await b.sup.maybeRun();
  eq(b.arms(), 3, "returning to running without a new edge must not re-arm");
  eq(b.sup.onTaskRuntime(true), false, "false->true is not an edge");
  eq(b.sup.onTaskRuntime(false), true, "a fresh true->false sample is a new edge");
  await b.sup.maybeRun();
  eq(b.edge().length, 1, "a new edge must re-arm exactly one retry");
  eq(b.arms(), 4, "only the new edge may extend the retry count");
  b.instance.dispose(); b.m.shell.remove();
});

test("Wave11B R2-3: rounds=maxRounds=5 still auto-analyzes for L1 read-only but stays capped for L2 autopilot", async () => {
  async function mountBudgetCase(l2AutoSendExperimental) {
    const h = createHarness({ rpcHandler: async (a, p) => {
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 10, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 5, muted: false, lastMessageAtMs: Date.now() - 1000 };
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
  eq(await mountBudgetCase(false), 1, "L1 read-only supervision must still auto-analyze at rounds=maxRounds=5");
  eq(await mountBudgetCase(true), 0, "L2 autopilot supervision must stay capped at rounds=maxRounds=5");
});

// ---- Wave 11B R3 (P1-04): background isolation across countdown, Advisor and refresh ----
test("Wave11B R3-1: L2 countdown stops on visibilitychange or a silent hidden transition before fill/send", async t => {
  const cases = await Promise.all([true, false].map(async fireEvent => {
    const h = createHarness({ rpcHandler(a, p) {
      const result = defaultRpc(a, p);
      if (a.endsWith("config:get")) return { ok: true, config: { ...SETTINGS, supervision: { l2AutoSendExperimental: true, maxRounds: 5 } } };
      if (a.endsWith("thread:state")) return { ...result, supervising: true, analyzedThrough: 0, lastMessageAtMs: Date.now() };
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
    includes(bubble(h).innerHTML, "后自动发送给主 AI", "立即暂停托管");
    h.document.hidden = true;
    if (fireEvent) events.fire("visibilitychange");
    return { h, m, clicks, immediate: bubble(h).innerHTML };
  }));
  await sleep(3600);
  deep(cases.map(({ clicks, m }) => ({ send: clicks.send, dispatch: m.calls.dispatch.length })),
    [{ send: 0, dispatch: 0 }, { send: 0, dispatch: 0 }]);
  excludes(cases[0].immediate, "立即暂停托管");
  includes(cases[0].immediate, "页面切到后台，自动托管已暂停。");

  const { h } = cases[0];
  let escalations = 0;
  const ctrl = h.hooks.createAutopilotController({ document: h.document, onStallEscalate: () => escalations++ });
  t.after(() => ctrl.dispose());
  const input = { supervising: true, l2AutoSendExperimental: true, muted: false, isRemote: false, verdict: "missing_items", draft: "请补齐并自测", rounds: 0, maxRounds: 5 };
  for (let i = 0; i < 2; i++) {
    const result = ctrl.evaluateAndSchedule(input);
    eq(result.scheduled, false);
    eq(result.pausedReason, "页面在后台，自动托管已暂停。");
  }
  eq(escalations, 0, "hidden evaluations must not trigger the consecutive-missing Advisor");
});

test("Wave11B R3-2: hidden supervision skips automatic Advisor without consuming the foreground trigger", async t => {
  const source = uiSource.replace(/\bdispose:\s*disposePlugin\b/, "$&,createSupervisionController");
  const h = makeHarness(dom, sandbox => vm.runInNewContext(source, sandbox, { filename: "ui.js" }));
  const instance = await mountPlugin(h);
  t.after(() => { h.document.hidden = false; instance.dispose(); });
  const advisorHint = { available: true, triggerReason: "stalled_progress", cooldownRemainingSecs: 0, autoRunsUsed: 0, maxAutoPerThread: 20 };
  const threadState = { ...defaultRpc("companion:thread:state", {}), supervising: true, advisorHint };
  const calls = [];
  const sup = instance.createSupervisionController({
    isDisposed: () => false, epoch: () => 1, isDocumentHidden: () => h.document.hidden,
    snapshot: () => ({ threadState, settings: SETTINGS, busyOp: null }),
    runAdvisor: async opts => { calls.push(opts); },
  });
  t.after(() => sup.dispose());
  h.document.hidden = true;
  await sup.maybeRun();
  eq(calls.length, 0, "no automatic Advisor while hidden");
  h.document.hidden = false;
  await sup.maybeRun(); await sup.maybeRun();
  deep(plain(calls), [{ automatic: true, trigger: "stalled_progress" }]);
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
  deep(counts(), before.map(n => n + 1), "visible SSE still refreshes and analyzes");
});
