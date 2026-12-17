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
  ok(pill()); includes(pill().className,"is-idle"); eq(pill().textContent,"小助手");
  mode="idle"; click(h,"refresh"); await sleep();
  // supervising variant
  const h2=await mounted((a,p)=>a.endsWith("thread:state")?{...defaultRpc(a,p),supervising:true,sync:{sequence:5,changed:1,blocked:0,state:"idle"}}:defaultRpc(a,p));
  includes(microPill(h2).textContent,"监工中");
  mode="waiting"; click(h,"analyze"); await sleep(); includes(pill().textContent,"帮选方案"); includes(pill().className,"is-ask");
  mode="complete"; click(h,"analyze"); await sleep(); includes(pill().textContent,"达标"); includes(pill().className,"is-ok");
  mode="idle"; click(h,"analyze"); await sleep(); includes(pill().textContent,"有漏项"); includes(pill().className,"is-warn");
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
