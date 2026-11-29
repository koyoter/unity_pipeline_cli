//! 单元测试本体，由 `src/mcp.rs` 末尾的
//! `#[cfg(test)] #[path = "../tests/mcp.rs"] mod tests;` 挂载为子模块
//! （子模块因此能访问父模块私有项）。Cargo.toml 已设 `autotests = false`，
//! cargo 不会把本文件误当独立集成测试编译。

use super::*;

/// 已经成功下发过工具表后，刷新失败（Editor 重启、token 轮换、暂时不可达）必须继续
/// 回最后一份工具表：回空表会让宿主注销全部工具，模型侧表现为 "MCP tool is not found"，
/// 且宿主不会自己重新 tools/list。
#[test]
fn failed_refresh_serves_last_known_catalog() {
    let missing_project = std::env::temp_dir().join("unity-pipeline-mcp-test-missing");
    let opts = Options {
        project_path: Some(missing_project.to_string_lossy().into_owned()),
        runtime: None,
        runtime_path: None,
        adb: None,
        adb_serial: None,
    };
    let ctx = RuntimeCtx::discover(&opts);
    let state = Mutex::new(None);
    let known = Mutex::new(None);
    let last = Mutex::new(Some(vec![json!({
        "name": "eval",
        "description": "cached",
        "inputSchema": { "type": "object" }
    })]));

    let (response, changed) = handle_tools_list(json!(7), &state, &opts, &ctx, &known, &last);

    assert!(!changed);
    assert_eq!(response["result"]["tools"][0]["name"], "eval");
}

/// 从未成功拿到过工具表时（Unity 还没起来）保持原有握手语义：回表让客户端完成
/// initialize + tools/list 而不是报协议错误；表内容是空窗期占位 editor_status。
#[test]
fn failed_refresh_without_cache_serves_editor_status_stub() {
    let missing_project = std::env::temp_dir().join("unity-pipeline-mcp-test-missing");
    let opts = Options {
        project_path: Some(missing_project.to_string_lossy().into_owned()),
        runtime: None,
        runtime_path: None,
        adb: None,
        adb_serial: None,
    };
    let ctx = RuntimeCtx::discover(&opts);
    let state = Mutex::new(None);
    let known = Mutex::new(None);
    let last = Mutex::new(None);

    let (response, changed) = handle_tools_list(json!(8), &state, &opts, &ctx, &known, &last);

    assert!(!changed);
    // 空窗期不再回纯空表：带一个 editor_status 本地工具，宿主不支持 list_changed
    // （trace 实证 Trae 3.4.24）时 agent 也有把手可调；但不算目录变化，不触发推送。
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "editor_status");
}

/// 降级模式：runtime 目标在 player 已死（无内存目录、连不上）时，回退到描述符旁的
/// 磁盘缓存目录，并始终附上本地 player_log_read——崩溃后 agent 仍有一只手。
#[test]
fn runtime_failed_refresh_serves_disk_cache_and_local_tool() {
    let dir = std::env::temp_dir().join(format!("unity-pipeline-mcp-rt-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let opts = Options {
        project_path: None,
        runtime: None,
        runtime_path: Some(dir.clone()),
        adb: None,
        adb_serial: None,
    };
    let ctx = RuntimeCtx::discover(&opts);
    assert!(ctx.is_runtime);
    write_tools_cache(&dir, &[json!({ "name": "console.get", "description": "cached" })]);

    let state = Mutex::new(None);
    let known = Mutex::new(None);
    let last = Mutex::new(None);

    let (response, changed) = handle_tools_list(json!(9), &state, &opts, &ctx, &known, &last);

    assert!(!changed);
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "console.get");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    assert!(names.contains(&"player_status"));
    assert_eq!(*names.last().unwrap(), "player_log_read");
    fs::remove_dir_all(&dir).ok();
}

/// player_log_read 是本地工具：显式 path + lines 只做「读文件 + 截尾部」，不碰任何服务器。
#[test]
fn player_log_read_returns_capped_tail() {
    let file = std::env::temp_dir().join(format!("unity-pipeline-log-{}.txt", std::process::id()));
    fs::write(&file, (1..=10).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")).unwrap();
    let ctx = RuntimeCtx {
        is_runtime: true,
        runtime: None,
        runtime_path: None,
        adb: None,
        dir: None,
        log_path: None,
    };

    let text = player_log_text(&json!({ "path": file.to_string_lossy(), "lines": 3 }), &ctx).unwrap();
    assert!(text.contains("line 10"));
    assert!(text.contains("line 8"));
    assert!(!text.contains("line 7"));

    // lines 缺省 400、垃圾值被夹回边界，不 panic。
    assert!(player_log_text(&json!({ "path": file.to_string_lossy() }), &ctx).is_ok());
    assert!(player_log_text(&json!({ "path": file.to_string_lossy(), "lines": 0 }), &ctx).is_ok());

    // 无 path 且未自动定位 → 明确报错并提示显式传 path。
    let err = player_log_text(&json!({}), &ctx).unwrap_err().to_string();
    assert!(err.contains("path"));

    fs::remove_file(&file).ok();
}

/// 日志时间戳必须能和 Unity / 宿主日志直接对齐；用两个公认的 epoch 值钉住换算。
#[test]
fn iso8601_matches_known_epochs() {
    assert_eq!(iso8601_utc(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso8601_utc(1_700_000_000_000), "2023-11-14T22:13:20.000Z");
    assert_eq!(iso8601_utc(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
}

/// token 原文不能进日志，但不同 token 的指纹必须可区分。
#[test]
fn token_fingerprint_is_short_and_not_the_token() {
    let token = "super-secret-token";
    let fingerprint = token_fingerprint(Some(token));
    assert_eq!(fingerprint.len(), 8);
    assert_ne!(fingerprint, token);
    assert_ne!(
        fingerprint,
        token_fingerprint(Some("another-token"))
    );
    assert_eq!(token_fingerprint(None), "none");
    assert_eq!(token_fingerprint(Some("")), "none");
}

/// 0.9 分组目录：`command` 是带空格的全名，工具名取它并把空格换成点号——点号形式
/// 服务端接受（live 0.9 实测过）、跨组唯一。裸 `name`（"create"）会跨组撞车，绝不能用。
#[test]
fn tool_name_dots_the_grouped_full_name() {
    let cmd = pipeline::PipelineCommand {
        command: Some("asset create".to_owned()),
        name: Some("create".to_owned()),
        ..empty_cmd()
    };
    assert_eq!(pipeline::tool_name(&cmd).as_deref(), Some("asset.create"));

    // 多级组：点号本来就存在，只有组分隔空格被替换。
    let nested = pipeline::PipelineCommand {
        command: Some("animation.animator add_state".to_owned()),
        name: Some("add_state".to_owned()),
        ..empty_cmd()
    };
    assert_eq!(
        pipeline::tool_name(&nested).as_deref(),
        Some("animation.animator.add_state")
    );

    // 无组命令的全名没有空格，原样即点号形式。
    let bare = pipeline::PipelineCommand {
        command: Some("ping".to_owned()),
        name: Some("ping".to_owned()),
        ..empty_cmd()
    };
    assert_eq!(pipeline::tool_name(&bare).as_deref(), Some("ping"));
}

/// 0.8 及更老的目录没有 `command` 字段，`name` 就是完整扁平名（如 run_tests），
/// 原样转发、不做任何转换。
#[test]
fn tool_name_falls_back_to_flat_name_for_pre_group_catalogs() {
    let cmd = pipeline::PipelineCommand {
        command: None,
        name: Some("run_tests".to_owned()),
        ..empty_cmd()
    };
    assert_eq!(pipeline::tool_name(&cmd).as_deref(), Some("run_tests"));

    let unnamed = pipeline::PipelineCommand {
        command: None,
        name: None,
        ..empty_cmd()
    };
    assert!(pipeline::tool_name(&unnamed).is_none());
}

fn empty_cmd() -> pipeline::PipelineCommand {
    pipeline::PipelineCommand {
        command: None,
        name: None,
        description: None,
        parameters: Vec::new(),
        schema: None,
        read_only: None,
        destructive: None,
        idempotent: None,
    }
}

/// 预算只看参数形状：显式 `timeout`（秒）优先，`timeout_s`（0.9 前的拼写）兜底，
/// 都没有时用 schema 里声明的 default，最后才是 60s 客户端默认。不认识任何命令名。
#[test]
fn tool_budget_reads_timeout_shape_only() {
    // 显式 timeout。
    let budget = tool_budget(&json!({"timeout": 300}), None);
    assert_eq!(budget.server_ms, Some(300_000));

    // 0.9 前的拼写 timeout_s（wait_for）。
    let budget = tool_budget(&json!({"timeout_s": 120}), None);
    assert_eq!(budget.server_ms, Some(120_000));

    // 调用方没传，但命令 schema 声明了 default（test run 默认 600）。
    let schema = json!({
        "type": "object",
        "properties": { "timeout": { "type": "number", "default": 600 } }
    });
    let budget = tool_budget(&json!({}), Some(&schema));
    assert_eq!(budget.server_ms, Some(600_000));

    // 什么都没有：60s 默认。
    let budget = tool_budget(&json!({}), None);
    assert_eq!(budget.server_ms, Some(60_000));

    // 非正数忽略，避免把垃圾值放大成无限等待。
    let budget = tool_budget(&json!({"timeout": 0}), None);
    assert_eq!(budget.server_ms, Some(60_000));
}

/// 成图与失败标记都按结果形状触发，与命令名无关：任何命令返回 encoding=png+base64
/// 都要变成 image content（宿主不会渲染 JSON 文本里的 base64），任何 success:false
/// 信封都要标 isError。
#[test]
fn shape_tool_result_triggers_on_shape_alone() {
    // PNG 形状 → image content。
    let shaped = shape_tool_result(
        &json!({
            "encoding": "png",
            "base64": "aW1n",
            "savedPath": "Screenshots/foo.png",
        }),
        None,
    );
    assert_eq!(shaped["content"][0]["type"], "image");
    assert_eq!(shaped["content"][0]["data"], "aW1n");
    assert_eq!(shaped["content"][0]["mimeType"], "image/png");
    assert_eq!(shaped["content"][1]["type"], "text");

    // success:false 信封 → isError。
    let failed = shape_tool_result(&json!({"success": false, "error": "boom"}), None);
    assert_eq!(failed["isError"], true);

    // 普通结果原样文本，不带 isError。
    let plain = shape_tool_result(&json!({"answer": 42}), None);
    assert_eq!(plain["content"][0]["type"], "text");
    assert!(plain.get("isError").is_none());
}

/// 包 1.0+ 的 effect 提示应映射到 MCP 标准的 annotations 槽；未声明 effect
/// 的命令必须整体不带 annotations（"未声明"≠"声明为 false"，宿主按自己的
/// 保守默认走）。
#[test]
fn effect_annotations_map_to_mcp_hints() {
    // 全部经 serde 构造，顺带覆盖 catalog JSON → 结构体的反序列化路径。
    // 上游 BasePipelineServer.WithEffectHints 的四种声明形态：
    let read_only: PipelineCommand = serde_json::from_value(json!({
        "name": "console.get", "readOnly": true, "destructive": false, "idempotent": true
    }))
    .unwrap();
    let annotations = effect_annotations(&read_only).unwrap();
    assert_eq!(annotations["readOnlyHint"], true);
    assert_eq!(annotations["destructiveHint"], false);
    assert_eq!(annotations["idempotentHint"], true);

    let destructive: PipelineCommand = serde_json::from_value(json!({
        "name": "script.eval", "readOnly": false, "destructive": true, "idempotent": false
    }))
    .unwrap();
    let annotations = effect_annotations(&destructive).unwrap();
    assert_eq!(annotations["readOnlyHint"], false);
    assert_eq!(annotations["destructiveHint"], true);
    assert_eq!(annotations["idempotentHint"], false);

    // Unspecified：三个布尔整体缺席 → 无 annotations。
    let unspecified: PipelineCommand =
        serde_json::from_value(json!({ "name": "runtime status" })).unwrap();
    assert!(unspecified.read_only.is_none());
    assert!(effect_annotations(&unspecified).is_none());
}

/// 编辑器模式的 watcher 锁定路径：锁定的项目描述符消失（编辑器被关掉）必须清锁、
/// 清缓存连接并回 None，而不是每 tick 拿着一个读不到描述符的路径空转。扫描走
/// 非 Unity 项目的显式 project_path，保证测试不依赖机器上是否有真实编辑器在跑。
#[test]
fn watcher_lock_clears_when_descriptor_gone() {
    let missing_project = std::env::temp_dir().join("unity-pipeline-mcp-test-missing");
    let opts = Options {
        project_path: Some(missing_project.to_string_lossy().into_owned()),
        runtime: None,
        runtime_path: None,
        adb: None,
        adb_serial: None,
    };
    let ctx = RuntimeCtx::discover(&opts);
    assert!(!ctx.is_runtime);

    let mut locked = Some(missing_project.clone());
    let state = Mutex::new(None);
    let target = resolve_watcher_target(
        &ctx,
        opts.project_path.as_deref(),
        &mut locked,
        &state,
    );

    assert!(target.is_none());
    assert!(locked.is_none());
    assert!(state.lock().unwrap().is_none());
}

/// 空窗期占位工具:编辑器模式且目录为空时列表带 editor_status(宿主不支持 list_changed
/// 时的自救把手——trace 实证 Trae 3.4.24 收到通知不重拉);一旦有目录就不再带,支持
/// 通知的宿主看到的列表保持干净;runtime 模式行为不变(仍只带两个 player 本地工具)。
#[test]
fn editor_status_stub_appears_only_when_catalog_empty() {
    let missing_project = std::env::temp_dir().join("unity-pipeline-mcp-test-missing");
    let opts = Options {
        project_path: Some(missing_project.to_string_lossy().into_owned()),
        runtime: None,
        runtime_path: None,
        adb: None,
        adb_serial: None,
    };
    let editor_ctx = RuntimeCtx::discover(&opts);
    assert!(!editor_ctx.is_runtime);

    // 空目录 → 带 stub。
    let empty = with_local_tools(vec![], &editor_ctx);
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0]["name"], "editor_status");
    assert_eq!(empty[0]["inputSchema"]["type"], "object");

    // 有目录 → 不带。
    let served = with_local_tools(
        vec![json!({"name": "eval", "inputSchema": {"type": "object"}})],
        &editor_ctx,
    );
    assert_eq!(served.len(), 1);
    assert_eq!(served[0]["name"], "eval");

    // runtime 模式不受影响:空目录也只带两个 player 本地工具。
    let rt_opts = Options {
        project_path: None,
        runtime: Some("whatever".to_owned()),
        runtime_path: None,
        adb: None,
        adb_serial: None,
    };
    let rt_ctx = RuntimeCtx::discover(&rt_opts);
    assert!(rt_ctx.is_runtime);
    let rt = with_local_tools(vec![], &rt_ctx);
    assert_eq!(rt.len(), 2);
    assert!(!rt.iter().any(|t| t["name"] == "editor_status"));
}

/// editor_status 本地路由:不触碰转发路径,不可达时以成功信封返回指引文本
/// (编辑器不在是它存在的意义,不是调用失败)。
#[test]
fn editor_status_call_answers_locally_when_unreachable() {
    let missing_project = std::env::temp_dir().join("unity-pipeline-mcp-test-missing");
    let opts = Options {
        project_path: Some(missing_project.to_string_lossy().into_owned()),
        runtime: None,
        runtime_path: None,
        adb: None,
        adb_serial: None,
    };
    let ctx = RuntimeCtx::discover(&opts);
    let state = Mutex::new(None);
    let last = Mutex::new(None);
    let resp = handle_tools_call(
        json!(1),
        &json!({ "params": { "name": "editor_status", "arguments": {} } }),
        &state,
        &opts,
        &ctx,
        &last,
    );
    assert!(resp.get("error").is_none());
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Unity Editor is NOT reachable"));
    assert!(text.contains("reconnect this MCP server"));
}
