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
test("NOTE-2/M6: manual complete stays in bubble as 达标 card (was: clears draft); auto complete stays silent", async () => {
  let count=0;
  const h=await mounted((a,p)=>a.endsWith(":analyze") && ++count===2 ?
    {analysis:{type:"Final",verdict:"complete",text:"这一轮都做完了",refs:[],primary_action:null},revision:3,rounds:1}:defaultRpc(a,p));
  click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"一键填入");
  click(h,"analyze"); await sleep(); includes(bubble(h).innerHTML,"这一轮达标了","这一轮都做完了"); excludes(bubble(h).innerHTML,"一键填入");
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
  includes(bubble(h).innerHTML,"小助手 · 随时问我","📊 看现在进度","🔍 验收这一轮","💬 翻译 AI 提问","🧠 请外援梳理","换 Claude 小橘人","直接问进度，或说句大白话让主 AI 听懂…");
  excludes(bubble(h).innerHTML,"direct_meta_subscription","local_proxy","anthropic_direct","计费路由代码");
});
test("M6 micro-pill tones: idle supervising, busy checking, warn, ask, ok, advisor", async () => {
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
  eq(microPill(h2).hidden,false); includes(microPill(h2).textContent,"监工中");
  mode="waiting"; click(h,"analyze"); await sleep(); eq(pill().hidden,false); includes(pill().textContent,"帮选方案"); includes(pill().className,"is-ask");
  mode="complete"; click(h,"analyze"); await sleep(); eq(pill().hidden,false); includes(pill().textContent,"达标"); includes(pill().className,"is-ok");
  mode="idle"; click(h,"analyze"); await sleep(); eq(pill().hidden,false); includes(pill().textContent,"有漏项"); includes(pill().className,"is-warn");
});
test("M6 quick pills dispatch analyze modes + advisor with bubble question", async () => {
  const h=await mounted((a,p)=>a.endsWith(":analyze")&&p.mode==="ask"
    ? {ok:true,analysis:{type:"Final",verdict:"complete",text:"进度回复",refs:[],primary_action:null},revision:3,rounds:1} : defaultRpc(a,p));
  h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h,"quick-progress"); await sleep();
  let call=rpcCalls(h,"analyze").at(-1); eq(call.mode,"ask"); eq(call.automatic,false); ok(call.text.includes("进度"));
  setBubbleInput(h,"梳理一下缺口"); bubbleAction(h,"quick-advisor"); await sleep();
  const adv=rpcCalls(h,"advisor:run").at(-1); ok(adv); eq(adv.automatic,false); eq(adv.question,"梳理一下缺口");
  includes(bubble(h).innerHTML,"外援深度建议","没有跑偏，先补自测再收尾");
  bubbleAction(h,"quick-check"); await sleep(); eq(rpcCalls(h,"analyze").at(-1).mode,"verdict"); eq(rpcCalls(h,"analyze").at(-1).automatic,false);
  bubbleAction(h,"quick-translate"); await sleep(); eq(rpcCalls(h,"analyze").at(-1).mode,"translate_question");
});
test("M6 manual loading stays open with cancel; errors become plain bubble text", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{ if(a.endsWith(":analyze")) await gate.promise; return defaultRpc(a,p); });
  h.mountComposer(); openBubble(h); await sleep(); bubbleAction(h,"quick-check"); await sleep(20);
  includes(bubble(h).innerHTML,"正在翻看聊天记录和 Git 改动","取消"); includes(microPill(h).textContent,"核对中");
  bubbleAction(h,"bubble-cancel"); await sleep(); ok(rpcCalls(h,"cancel").length>=1); gate.resolve(); await sleep();
  const h2=await mounted((a,p)=>a.endsWith(":analyze")?{ok:false,code:"REDACTION_BLOCKED",error:"raw-secret-token"}:defaultRpc(a,p));
  h2.mountComposer(); openBubble(h2); await sleep(); bubbleAction(h2,"quick-check"); await sleep();
  includes(bubble(h2).innerHTML,"敏感信息"); excludes(bubble(h2).innerHTML,"raw-secret-token");
});
test("M6 Ask multi-turn history (cap 6), IME guard, thread switch clears, draft survives repaint", async () => {
  const h=await mounted((a,p)=>a.endsWith(":analyze")&&p.mode==="ask"
    ? {ok:true,analysis:{type:"Final",verdict:"complete",text:"回复:"+p.text,refs:[],primary_action:null},revision:3,rounds:1} : defaultRpc(a,p));
  h.mountComposer(); openBubble(h); await sleep();
  let el=setBubbleInput(h,"第一问 <img src=x onerror=alert(1)>");
  submitBubble(h,el,{isComposing:true}); await sleep(); eq(rpcCalls(h,"analyze").length,0);
  submitBubble(h,el); await sleep();
  let call=rpcCalls(h,"analyze").at(-1); eq(call.mode,"ask"); deep(plain(call.history??[]),[]);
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
  setBubbleInput(h,"帮我把话说专业点"); bubbleAction(h,"bubble-rewrite"); await sleep();
  const rw=h.calls.filter(c=>c.action==="companion:rewrite").at(-1); ok(rw); eq(rw.payload.text,"帮我把话说专业点"); eq(drawerOpens,0);
  includes(bubble(h).innerHTML,"改写好了","一键填入");
  bubbleAction(h,"toggle-quick-settings"); await sleep();
  includes(bubble(h).innerHTML,"活泼动效","自动监工","自动请外援","静音本会话","高级脱敏与外援阈值"); eq(settingsOpens,0);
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
  includes(microPill(h).textContent,"外援建议"); includes(bubble(h).innerHTML,"外援深度建议");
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
test("M6 auto complete stays silent (no bubble pop); manual complete pill still lights 达标", async () => {
  const h=await mounted((a,p)=>{
    if(a.endsWith("thread:state")) return {supervising:true,sync:{sequence:9,state:"candidate_done",changed:1,blocked:0},analyzedThrough:5,revision:3,rounds:0,muted:false};
    if(a.endsWith(":analyze")) return {ok:true,analysis:{type:"Final",verdict:"complete",text:"都做完了",refs:[],primary_action:null},revision:3,rounds:1};
    return defaultRpc(a,p);
  });
  await sleep(30); eq(bubble(h).innerHTML,""); includes(microPill(h).textContent,"达标");
});
test("M6 title button prefers in-place bubble when composer anchored, falls back to drawer without", async () => {
  const h=await mounted(); let opens=0; h.ctx.openDrawer=()=>{opens++;};
  const btn=h.ctx.titleSlot.querySelector("button");
  btn.dispatch("click",{target:btn}); await sleep(); eq(opens,1); ok(bubble(h).innerHTML==="");
  h.mountComposer(); h.document.getElementById("t3-comp-mascot-host").hidden=false;
  btn.dispatch("click",{target:btn}); await sleep(); eq(opens,1); ok(bubble(h).innerHTML.includes("小助手"));
});
// ---- M6 R1 blind-review fixes (Astra xhigh P1-01..05 + NOTE1..3) ----
test("M6R1 P1-01: cancelled late analyze/advisor/handoff packets never fill, refetch or repaint", async () => {
  const gate=deferred();
  const h=await mounted(async(a,p)=>{ if(a.endsWith(":analyze")) await gate.promise; return defaultRpc(a,p); });
  const comp=h.mountComposer(); openBubble(h); await sleep();
  bubbleAction(h,"quick-check"); await sleep(20);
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
  excludes(bubble(h2).innerHTML,"外援深度建议","没有跑偏");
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
  bubbleAction(hr,"quick-check"); await sleep(20);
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
  bubbleAction(h,"quick-advisor"); bubbleAction(h,"quick-check"); bubbleAction(h,"bubble-handoff"); await sleep();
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
  bubbleAction(h2,"quick-check"); await sleep(20);
  includes(bubble(h2).innerHTML,"取消");
  bubbleAction(h2,"bubble-cancel"); await sleep();
  gate2.resolve(); gateA.resolve(); await sleep(40);
  eq(rpcCalls(h2,"brief:refresh").length,1);
});
test("M6R1 P1-03: Ask submit clears DOM+draft; background repaint keeps same input node; auto complete keeps open bubble", async () => {
  const h=await mounted((a,p)=>a.endsWith(":analyze")&&p.mode==="ask"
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
  includes(bubble(h2).innerHTML,"小助手");
  seq=10; click(h2,"refresh"); await sleep(60);
  ok(bubbleInput(h2)); includes(bubble(h2).innerHTML,"小助手");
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
  includes(microPill(h).textContent,"监工中");
  bubbleAction(h,"toggle-quick-settings"); await sleep();
  const mark=h.calls.length;
  bubble(h).dispatch("change",{target:{dataset:{bubbleSetting:"advisorAuto"},checked:false,value:"on",getAttribute() { return null; }}});
  await sleep(40);
  const after=h.calls.slice(mark).map(c=>c.action);
  const cfgIdx=after.indexOf("companion:config:set"), supIdx=after.indexOf("companion:supervise:start");
  ok(cfgIdx>=0 && supIdx>cfgIdx,"supervise:start must follow config:set: "+after.join(","));
  eq(serverSupervising,true);
  includes(microPill(h).textContent,"监工中");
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
  excludes(microPill(h2).textContent,"监工中");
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
  h2.mountComposer(); openBubble(h2); await sleep();
  bubbleAction(h2,"toggle-quick-settings"); await sleep();
  includes(bubble(h2).innerHTML,"本会话 7/10 轮");
  excludes(bubble(h2).innerHTML,"本会话 3/20 轮");
});

const flushRpc = () => new Promise(resolve => setImmediate(resolve));
async function savingWithSupervision(t, initial, startGate, stopGate) {
  const config = deferred();
  let supervising = initial;
  const h = await mounted(async (a,p) => {
    if (a.endsWith("thread:state")) return { ...defaultRpc(a,p), supervising: p.threadId === "t1" && supervising };
    if (a.endsWith("config:set")) {
      await config.promise;
      supervising = false; // Saving replaces the service and clears its supervision state.
    }
    if (a.endsWith("supervise:start")) {
      if (startGate) await startGate.promise;
      supervising = true;
    }
    if (a.endsWith("supervise:stop")) {
      if (stopGate) await stopGate.promise;
      supervising = false;
    }
    return defaultRpc(a,p);
  });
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
    h, config, toggle: checked => quick("supervising", checked),
    trace: () => h.calls.slice(mark).map(c => c.action),
    check(on) {
      eq(supervising, on);
      includes(pane(h).innerHTML, on ? "L1 连续监工进行中" : "连续监工未开启");
      eq(microPill(h).textContent.includes("监工中"), on);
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
  const { h, config, toggle, check } = await savingWithSupervision(t, false);
  toggle(true);
  await flushRpc();
  check(true);
  config.resolve();
  await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, 2);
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
  excludes(microPill(h).textContent, "监工中");
  stop.resolve(); await flushRpc();
  check(false);
});

test("M6R3: config:set from the previous thread cannot rearm the new thread", async t => {
  const { h, config, check } = await savingWithSupervision(t, true);
  local(h,"t2"); await flushRpc();
  eq(rpcCalls(h,"thread:state").at(-1).threadId, "t2");
  config.resolve(); await flushRpc();
  eq(rpcCalls(h,"supervise:start").length, 0);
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
  ok(askActionsEl.querySelector('[data-bubble-action="bubble-rewrite"]') && askActionsEl.querySelector('[data-bubble-action="bubble-ask"]'));
  ok(footEl.querySelector('[data-bubble-action="bubble-handoff"]') && footEl.querySelector('[data-bubble-action="open-drawer"]'));
  setBubbleInput(h, "保持同一输入节点");
  bubbleAction(h, "toggle-quick-settings"); await sleep();
  eq(bubbleInput(h), inp0); eq(bubbleInput(h).value, "保持同一输入节点");
  includes(uiSource, "小助手思考超时了，我没自动重试，稍后再试。");
  const hDead = await mounted((a, p) => a.endsWith(":analyze") ? { ok: false, code: "DEADLINE_EXCEEDED", error: "raw-timeout" } : defaultRpc(a, p));
  hDead.mountComposer(); openBubble(hDead); await sleep(); bubbleAction(hDead, "quick-check"); await sleep();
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

test("M8 defaults sync: effort medium, timeout 60, maxRounds 5 clamped 1..20, settings input max=20", async () => {
  const h = await mounted(), hooks = h.hooks;
  eq(typeof hooks.narrowSettings, "function"); eq(typeof hooks.clampMaxRounds, "function"); eq(typeof hooks.clampTimeoutSecs, "function");
  const d = hooks.narrowSettings({});
  eq(d.effort, "medium"); eq(d.timeoutSecs, 60); eq(d.supervision.maxRounds, 5); eq(d.supervision.l2AutoSendExperimental, false);
  eq(hooks.clampMaxRounds(0), 1); eq(hooks.clampMaxRounds(1), 1); eq(hooks.clampMaxRounds(20), 20);
  eq(hooks.clampMaxRounds(21), 20); eq(hooks.clampMaxRounds(999), 20); eq(hooks.clampMaxRounds(NaN), 5);
  eq(hooks.clampTimeoutSecs(NaN), 60); eq(hooks.clampTimeoutSecs(0), 1); eq(hooks.clampTimeoutSecs(999), 90);
  const html = pane(h, true).innerHTML;
  includes(html, 'name="companionMaxRounds"', 'min="1"', 'max="20"', "自动连干（3 秒倒计时可急停）", "3 秒倒计时且可一键急停");
});

test("M8 supervise bar: toggle + mode seg switch between assist and autopilot", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep(30);
  includes(bubble(h).innerHTML, "t3-comp-supervise-bar", "○ 开启监工", "非托管·预测", "⚡ 托管·连干", "0/2轮");
  const assistBtn = () => bubble(h).querySelector('[data-bubble-action="mode-assist"]');
  const autoBtn = () => bubble(h).querySelector('[data-bubble-action="mode-autopilot"]');
  const toggleBtn = () => bubble(h).querySelector('[data-bubble-action="toggle-supervise"]');
  ok(assistBtn().className.includes("is-active")); ok(!autoBtn().className.includes("is-autopilot"));
  bubbleAction(h, "mode-autopilot"); await sleep(60);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === true));
  ok(rpcCalls(h, "supervise:start").length >= 1);
  includes(bubble(h).innerHTML, "● 监工中");
  ok(toggleBtn().className.includes("is-on")); ok(autoBtn().className.includes("is-autopilot")); ok(!assistBtn().className.includes("is-active"));
  bubbleAction(h, "mode-assist"); await sleep(60);
  ok(rpcCalls(h, "config:set").some((p) => p.config?.supervision?.l2AutoSendExperimental === false));
  includes(bubble(h).innerHTML, "● 监工中");
  bubbleAction(h, "toggle-supervise"); await sleep(60);
  ok(rpcCalls(h, "supervise:stop").length >= 1);
  includes(bubble(h).innerHTML, "○ 开启监工");
});

test("M8 remote session forbids autopilot mode with inline error and untouched config", async () => {
  const h = await mounted();
  h.mountComposer(); openBubble(h); await sleep();
  switchContext(h, { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "t1" }); await sleep();
  openBubble(h); await sleep();
  const before = rpcCalls(h, "config:set").filter((p) => p.config?.supervision?.l2AutoSendExperimental === true).length;
  bubbleAction(h, "mode-autopilot"); await sleep(60);
  includes(bubble(h).innerHTML, "自动托管仅支持本机项目会话，远端会话请使用非托管预测。");
  eq(rpcCalls(h, "config:set").filter((p) => p.config?.supervision?.l2AutoSendExperimental === true).length, before);
});

test("M8 quick-predict pill + complete-with-draft predict card; complete-without-draft silent", async () => {
  const tr = (zh) => zh;
  const h0 = await mounted(), hooks = h0.hooks;
  eq(typeof hooks.buildBubbleFromFinal, "function");
  const draftFinal = { type: "Final", verdict: "complete", text: "下一步建议", refs: [], primary_action: { draft_prompt: "请先补回归测试再收尾" } };
  const autoDraft = hooks.buildBubbleFromFinal(draftFinal, "Ember", tr, { automatic: true, mode: "verdict" });
  ok(autoDraft); includes(autoDraft.title, "💡 预测下一步 · Ember"); eq(autoDraft.tagTone, "is-predict");
  includes(autoDraft.primaryLabel, "一键填入", "请先补回归测试");
  eq(hooks.buildBubbleFromFinal({ ...draftFinal, primary_action: null }, "Ember", tr, { automatic: true, mode: "verdict" }), null);
  const manualPredict = hooks.buildBubbleFromFinal(draftFinal, "Ember", tr, { automatic: false, mode: "predict_next" });
  includes(manualPredict.title, "💡 预测下一步 · Ember"); eq(manualPredict.tagTone, "is-predict");
  const manualComplete = hooks.buildBubbleFromFinal({ ...draftFinal, primary_action: null }, "Ember", tr, { automatic: false, mode: "verdict" });
  eq(manualComplete.title, "这一轮达标了");
  const h = await mounted((a, p) => a.endsWith(":analyze") && p.mode === "predict_next"
    ? { ok: true, analysis: draftFinal, revision: 3, rounds: 1 } : defaultRpc(a, p));
  h.mountComposer(); openBubble(h); await sleep();
  includes(bubble(h).innerHTML, "✨ 预测下一步");
  bubbleAction(h, "quick-predict"); await sleep();
  const call = rpcCalls(h, "analyze").at(-1); eq(call.mode, "predict_next"); eq(call.automatic, false);
  includes(bubble(h).innerHTML, "💡 预测下一步");
  includes(uiSource, "正在结合项目进度预测你的下一步需求…");
  const h2 = await mounted((a, p) => {
    if (a.endsWith("thread:state")) return { supervising: true, sync: { sequence: 9, state: "candidate_done", changed: 1, blocked: 0 }, analyzedThrough: 5, revision: 3, rounds: 0, muted: false };
    if (a.endsWith(":analyze")) return { ok: true, analysis: draftFinal, revision: 3, rounds: 1 };
    return defaultRpc(a, p);
  });
  await sleep(60);
  includes(bubble(h2).innerHTML, "💡 预测下一步");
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
  eq(hooks.deriveMicroPill({ busyOp: "ask", verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 3, autopilotEnabled: true }).text, "⚡ 3s 自动发");
  eq(hooks.deriveMicroPill({ busyOp: null, verdict: null, supervising: true, muted: false, hint: null, adviceFresh: false, autopilotSecs: 0, autopilotEnabled: true }).text, "⚡ 托管监工中");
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
  includes(bubble(h).innerHTML, "● 监工中");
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
  bubbleAction(h, "mode-autopilot"); await sleep(30); // config:set now parked on the gate
  bubbleAction(h, "toggle-supervise"); await sleep(30); // user explicitly closes supervision meanwhile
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
  t.after(() => { h.instance.dispose(); translation.resolve({}); });
  includes(bubble(h).innerHTML, "后自动发送给主 AI");
  h.ctx.request = (action, payload) => {
    if (action === "companion:thread:state") return candidate(11, "waiting_user");
    if (action === "companion:analyze" && payload.mode === "translate_question") return translation.promise;
    return request(action, payload);
  };
  click(h, "refresh"); await sleep(50);
  includes(bubble(h).innerHTML, "正在翻译 AI 的问题");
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
