import { useMemo, useState, type ReactNode } from 'react';
import { computeLineDiff } from './lineDiff';
import {
  CheckCircleFilled,
  CloseCircleFilled,
  FileTextOutlined,
  FolderOpenOutlined,
  NodeIndexOutlined,
} from '@ant-design/icons';

type JsonValue = string | number | boolean | null | JsonValue[] | JsonObject;
type JsonObject = { [key: string]: JsonValue };

const FIELD_LABELS: Record<string, string> = {
  action: '动作',
  background: '后台运行',
  before_seq: '更早于序号',
  catch_up: '补跑',
  category: '分类',
  choices: '选项',
  clear_enabled_toolsets: '清空工具集',
  command: '命令',
  content: '内容',
  context: '上下文',
  context_from: '上下文来源',
  continuity: '延续上次输出',
  data: '输入内容',
  deliver: '投递目标',
  delegation_id: '委派 ID',
  description: '描述',
  enabled_toolsets: '启用工具集',
  failure_deliver: '失败投递',
  file_content: '文件内容',
  file_path: '文件路径',
  glob: '匹配模式',
  goal: '目标',
  grace_minutes: '宽限分钟',
  id: '进程 ID',
  include_disabled: '包含已停用任务',
  job_id: '任务 ID',
  limit: '数量限制',
  merge: '合并模式',
  message: '消息',
  monitor: '监控',
  multi_select: '允许多选',
  name: '名称',
  new: '替换为',
  new_string: '新文本',
  no_agent: '仅运行脚本',
  notify: '完成通知',
  offset: '偏移',
  old: '原文本',
  old_string: '旧文本',
  operations: '操作列表',
  order: '排序',
  output_mode: '输出模式',
  parent: '父任务',
  path: '路径',
  paused: '暂停',
  paused_reason: '暂停原因',
  prompt: '提示词',
  questions: '问题列表',
  reason: '原因',
  repeat: '重复次数',
  replace_all: '全部替换',
  run_at: '指定运行时间',
  schedule: '计划',
  script: '脚本',
  session_id: '会话 ID',
  skill: '技能',
  skills: '技能列表',
  sort: '排序',
  status: '状态',
  subagent_id: '子代理 ID',
  target: '目标',
  tasks: '任务列表',
  timeout: '超时（秒）',
  timezone: '时区',
  todos: '任务清单',
  window: '上下文范围',
  workdir: '工作目录',
  wrap_response: '包装回复',
  around_message_id: '锚点消息 ID',
  query: '查询',
  pattern: '匹配模式',
  context_lines: '上下文行数',
};

const TOOL_FIELD_LABELS: Record<string, Record<string, string>> = {
  terminal: { workdir: '工作目录', timeout: '超时（秒）', background: '后台运行' },
  read_file: { path: '文件路径', offset: '起始行', limit: '行数限制' },
  write_file: { path: '文件路径', content: '写入内容' },
  patch: { path: '文件路径' },
  view_image: { path: '图片路径' },
  send_file: { path: '文件路径' },
  search_files: {
    pattern: '正则表达式',
    path: '搜索路径',
    glob: '路径过滤',
    output_mode: '输出模式',
    context: '上下文行数',
    offset: '结果偏移',
    limit: '结果限制',
  },
  list_files: {
    path: '目录路径',
    glob: '匹配模式',
    order: '排序方式',
    limit: '文件数量限制',
  },
  process: { offset: '日志偏移', limit: '日志行数', data: '标准输入' },
  session_search: {
    before_seq: '早于序号',
    window: '上下文消息数',
    offset: '结果偏移',
    limit: '结果数量',
  },
  todo_list: { merge: '合并更新' },
  delegate_task: { action: '操作', goal: '目标任务', context: '任务背景' },
  cronjob_manage: {
    job_id: '任务 ID',
    prompt: '任务提示词',
    schedule: '执行计划',
    deliver: '投递目标',
    failure_deliver: '失败投递目标',
  },
  memory_manage: { old_string: '旧文本', new_string: '新文本', replace_all: '全部替换' },
  skill_manage: {
    old_string: '旧文本',
    new_string: '新文本',
    replace_all: '全部替换',
    file_path: '支撑文件路径',
    file_content: '支撑文件内容',
  },
};

const TODO_STATUS_LABELS: Record<string, string> = {
  pending: '待处理',
  in_progress: '进行中',
  completed: '已完成',
  cancelled: '已取消',
};

const ACTION_LABELS: Record<string, string> = {
  add: '新增',
  append: '追加',
  cancel: '取消',
  create: '创建',
  delete: '删除',
  doctor: '诊断',
  edit: '编辑',
  incidents: '异常记录',
  kill: '终止',
  list: '列出',
  log: '日志',
  notepad: '记事本',
  patch: '修补',
  pause: '暂停',
  poll: '轮询',
  remove: '删除',
  remove_file: '移除文件',
  resume: '恢复',
  run: '运行',
  runs: '运行记录',
  spawn: '派发',
  status: '状态',
  steer: '纠偏',
  stop: '停止',
  submit: '提交输入',
  tick: '触发检查',
  update: '更新',
  wait: '等待',
  write_file: '写入文件',
  write: '写入',
};

const PATH_KEYS: Record<string, true> = {
  path: true,
  workdir: true,
  file_path: true,
  session_id: true,
  job_id: true,
  delegation_id: true,
  subagent_id: true,
  around_message_id: true,
  id: true,
  name: true,
};

const BLOCK_KEYS: Record<string, true> = {
  command: true,
  content: true,
  context: true,
  data: true,
  description: true,
  file_content: true,
  goal: true,
  message: true,
  new: true,
  new_string: true,
  old: true,
  old_string: true,
  prompt: true,
  script: true,
};

function labelFor(toolName: string | undefined, key: string): string {
  if (toolName && TOOL_FIELD_LABELS[toolName]?.[key]) {
    return TOOL_FIELD_LABELS[toolName][key];
  }
  return FIELD_LABELS[key] ?? key;
}

function parseArgs(raw: string): JsonObject | null {
  const trimmed = raw.trim();
  if (!trimmed) return {};
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return parsed as JsonObject;
    }
  } catch {
    // Malformed calls are rejected server-side; show the raw wire text below.
  }
  return null;
}

function isScalar(value: JsonValue): value is string | number | boolean | null {
  return value === null || ['string', 'number', 'boolean'].includes(typeof value);
}

function humanizeAction(value: string): string {
  return ACTION_LABELS[value] ?? value.replaceAll('_', ' ');
}

function renderPrimitive(key: string, value: string | number | boolean | null): ReactNode {
  if (value === null) return <span className="tool-input-muted">—</span>;
  if (typeof value === 'boolean') {
    return (
      <span className="tool-input-bool">
        {value ? '是' : '否'}
      </span>
    );
  }
  if (typeof value === 'number') {
    return <span className="tool-input-number">{value}</span>;
  }
  if (!value) return <span className="tool-input-muted">（空）</span>;
  if (BLOCK_KEYS[key] || value.includes('\n') || value.length > 120) {
    return <pre className="tool-input-code">{value}</pre>;
  }
  if (PATH_KEYS[key]) {
    return <code className="tool-input-path">{value}</code>;
  }
  if (key === 'action') {
    return <span className="tool-input-action">{humanizeAction(value)}</span>;
  }
  return <span className="tool-input-text">{value}</span>;
}

function renderObject(value: JsonObject, toolName?: string): ReactNode {
  const entries = Object.entries(value);
  if (entries.length === 0) return <span className="tool-input-muted">（无）</span>;
  return (
    <div className="tool-input-nested">
      <FieldGrid value={value} toolName={toolName} />
    </div>
  );
}

function renderTodoList(items: JsonValue[]): ReactNode {
  if (items.length === 0) {
    return <span className="tool-input-muted">读取当前任务清单</span>;
  }
  return (
    <div className="tool-input-items">
      {items.map((item, index) => {
        if (!item || typeof item !== 'object' || Array.isArray(item)) {
          return (
            <div className="tool-input-item" key={`todo-${index}`}>
              {renderValue('todos', item)}
            </div>
          );
        }
        const todo = item as JsonObject;
        const status = typeof todo.status === 'string' ? todo.status : 'pending';
        const statusClass =
          status === 'completed'
            ? 'is-done'
            : status === 'in_progress'
              ? 'is-progress'
              : status === 'cancelled'
                ? 'is-cancelled'
                : 'is-pending';
        const content = typeof todo.content === 'string' ? todo.content : '（未命名任务）';
        return (
          <div className={`tool-input-item tool-todo-item ${statusClass}`} key={`todo-${index}`}>
            <span className="tool-todo-status">
              {status === 'completed' ? (
                <CheckCircleFilled />
              ) : status === 'cancelled' ? (
                <CloseCircleFilled />
              ) : (
                <NodeIndexOutlined />
              )}
            </span>
            <div className="tool-todo-main">
              <span className="tool-todo-content">{content}</span>
              <span className="tool-todo-meta">
                {TODO_STATUS_LABELS[status] ?? humanizeAction(status)}
                {typeof todo.id === 'string' && todo.id ? ` · #${todo.id}` : ''}
                {typeof todo.parent === 'string' && todo.parent ? ` · 父任务 ${todo.parent}` : ''}
              </span>
            </div>
          </div>
        );
      })}
    </div>
  );
}

function renderStructuredList(key: string, items: JsonValue[], toolName?: string): ReactNode {
  if (key === 'todos') return renderTodoList(items);
  if (items.length === 0) return <span className="tool-input-muted">（无）</span>;
  if (items.every(isScalar)) {
    return (
      <div className="tool-input-chips">
        {items.map((item, index) => (
          <span className="tool-input-chip" key={`${key}-${index}`}>
            {item === null ? '—' : String(item)}
          </span>
        ))}
      </div>
    );
  }
  return (
    <div className="tool-input-items">
      {items.map((item, index) => {
        if (item && typeof item === 'object' && !Array.isArray(item)) {
          const obj = item as JsonObject;
          const heading =
            typeof obj.goal === 'string'
              ? obj.goal
              : typeof obj.content === 'string'
                ? obj.content
                : typeof obj.question === 'string'
                  ? obj.question
                  : typeof obj.action === 'string'
                    ? humanizeAction(obj.action)
                    : `#${index + 1}`;
          const omit = new Set<string>();
          if (typeof obj.goal === 'string') omit.add('goal');
          else if (typeof obj.content === 'string') omit.add('content');
          else if (typeof obj.question === 'string') omit.add('question');
          const rest = Object.fromEntries(
            Object.entries(obj).filter(([field]) => !omit.has(field)),
          );
          return (
            <div className="tool-input-item tool-input-object-item" key={`${key}-${index}`}>
              <div className="tool-input-item-heading">{heading}</div>
              {Object.keys(rest).length > 0 && <FieldGrid value={rest} toolName={toolName} />}
            </div>
          );
        }
        return (
          <div className="tool-input-item" key={`${key}-${index}`}>
            {renderValue(key, item, toolName)}
          </div>
        );
      })}
    </div>
  );
}

function renderValue(key: string, value: JsonValue, toolName?: string): ReactNode {
  if (isScalar(value)) return renderPrimitive(key, value);
  if (Array.isArray(value)) return renderStructuredList(key, value, toolName);
  return renderObject(value, toolName);
}

function FieldGrid({
  value,
  omit = [],
  toolName,
}: {
  value: JsonObject;
  omit?: string[];
  toolName?: string;
}): ReactNode {
  const skip = new Set(omit);
  const entries = Object.entries(value).filter(([key]) => !skip.has(key));
  if (entries.length === 0) {
    return <span className="tool-input-muted">无参数</span>;
  }
  return (
    <div className="tool-input-grid">
      {entries.map(([key, raw]) => (
        <div
          className={`tool-input-field ${
            !isScalar(raw) || (typeof raw === 'string' && (BLOCK_KEYS[key] || raw.length > 120))
              ? 'is-wide'
              : ''
          }`}
          key={key}
        >
          <span className="tool-input-label">{labelFor(toolName, key)}</span>
          <div className="tool-input-value">{renderValue(key, raw, toolName)}</div>
        </div>
      ))}
    </div>
  );
}

function TerminalInput({ args }: { args: JsonObject }) {
  const command = typeof args.command === 'string' ? args.command : '';
  const meta = Object.fromEntries(
    Object.entries(args).filter(([key]) => key !== 'command'),
  ) as JsonObject;
  return (
    <>
      <div className="tool-input-section">
        <div className="tool-input-section-label">
          <FileTextOutlined /> 命令
        </div>
        <pre className="tool-input-code tool-input-command">{command || '（空命令）'}</pre>
      </div>
      {Object.keys(meta).length > 0 && (
        <div className="tool-input-meta-grid">
          <FieldGrid value={meta} toolName="terminal" />
        </div>
      )}
    </>
  );
}

function LineDiffView({ oldText, newText }: { oldText: string; newText: string }) {
  const [expandAll, setExpandAll] = useState(false);
  const rows = useMemo(
    () => computeLineDiff(oldText, newText, expandAll ? 1_000_000 : 2),
    [oldText, newText, expandAll],
  );
  return (
    <div className="tool-diff" role="group" aria-label="文本差异对比">
      {rows.length === 0 && (
        <div className="diff-row">
          <span className="diff-gutter"> </span>
          <code className="diff-text">（空）</code>
        </div>
      )}
      {rows.map((row) => {
        if (row.type === "fold") {
          return (
            <button
              key={row.id}
              type="button"
              className="diff-fold"
              onClick={() => setExpandAll(true)}
            >
              ⋯ 省略 {row.count ?? 0} 行未更改内容（点击展开全部）
            </button>
          );
        }
        const sign = row.type === "added" ? "+" : row.type === "removed" ? "-" : " ";
        return (
          <div key={row.id} className={`diff-row is-${row.type}`}>
            <span className="diff-gutter">{sign}</span>
            <code className="diff-text">{row.text || " "}</code>
          </div>
        );
      })}
    </div>
  );
}

function PatchInput({ args }: { args: JsonObject }) {
  const path = typeof args.path === 'string' ? args.path : '';
  const oldText = typeof args.old === 'string' ? args.old : '';
  const newText = typeof args.new === 'string' ? args.new : '';
  const meta = Object.fromEntries(
    Object.entries(args).filter(([key]) => !['path', 'old', 'new'].includes(key)),
  ) as JsonObject;
  return (
    <>
      {(path || Object.keys(args).length > 0) && (
        <div className="tool-input-section">
          <div className="tool-input-section-label">
            <FolderOpenOutlined /> 文件
          </div>
          <code className="tool-input-path">{path || '（未指定）'}</code>
        </div>
      )}
      <LineDiffView oldText={oldText} newText={newText} />
      {Object.keys(meta).length > 0 && <FieldGrid value={meta} toolName="patch" />}
    </>
  );
}

function TodoInput({ args }: { args: JsonObject }) {
  const todos = Array.isArray(args.todos) ? args.todos : null;
  const merge = args.merge === true;
  return (
    <>
      <div className="tool-input-section">
        <div className="tool-input-section-label">
          {merge ? '合并更新任务清单' : todos ? '替换任务清单' : '读取当前任务清单'}
        </div>
      </div>
      {todos ? (
        renderTodoList(todos)
      ) : (
        <span className="tool-input-muted">无额外参数</span>
      )}
    </>
  );
}

function MemoryInput({ args }: { args: JsonObject }) {
  const target = args.target === 'user' ? '用户资料' : '记忆笔记';
  const operations = Array.isArray(args.operations) ? args.operations : [];
  return (
    <>
      <div className="tool-input-section">
        <div className="tool-input-section-label">写入目标：{target}</div>
      </div>
      {renderStructuredList('operations', operations, 'memory')}
    </>
  );
}

function DelegateInput({ args }: { args: JsonObject }) {
  const tasks = Array.isArray(args.tasks) ? args.tasks : [];
  const goal = typeof args.goal === 'string' ? args.goal : null;
  const context = typeof args.context === 'string' ? args.context : null;
  const meta = Object.fromEntries(
    Object.entries(args).filter(([key]) => !['tasks', 'goal', 'context'].includes(key)),
  ) as JsonObject;
  return (
    <>
      {Object.keys(meta).length > 0 && <FieldGrid value={meta} toolName="delegate_task" />}
      {tasks.length > 0 && (
        <div className="tool-input-section">
          <div className="tool-input-section-label">委派任务（{tasks.length}）</div>
          {renderStructuredList('tasks', tasks, 'delegate_task')}
        </div>
      )}
      {goal && (
        <div className="tool-input-section">
          <div className="tool-input-section-label">目标任务</div>
          <pre className="tool-input-code">{goal}</pre>
        </div>
      )}
      {context && (
        <div className="tool-input-section">
          <div className="tool-input-section-label">任务背景</div>
          <pre className="tool-input-code">{context}</pre>
        </div>
      )}
    </>
  );
}

function ClarifyInput({ args }: { args: JsonObject }) {
  const questions = Array.isArray(args.questions) ? args.questions : [];
  return renderStructuredList('questions', questions, 'clarify');
}

export function ToolInputCard({
  name,
  argumentsText,
}: {
  name: string;
  argumentsText: string;
}) {
  const args = parseArgs(argumentsText);
  if (!args) {
    return (
      <div className="tool-input-card">
        <div className="tool-input-empty">
          <pre className="tool-input-code">{argumentsText || '无参数'}</pre>
        </div>
      </div>
    );
  }
  let body: ReactNode;
  switch (name) {
    case 'terminal':
      body = <TerminalInput args={args} />;
      break;
    case 'patch':
      body = <PatchInput args={args} />;
      break;
    case 'todo_list':
      body = <TodoInput args={args} />;
      break;
    case 'memory':
      body = <MemoryInput args={args} />;
      break;
    case 'delegate_task':
      body = <DelegateInput args={args} />;
      break;
    case 'clarify':
      body = <ClarifyInput args={args} />;
      break;
    default:
      body = <FieldGrid value={args} toolName={name} />;
      break;
  }
  return <div className="tool-input-card">{body}</div>;
}
