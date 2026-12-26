use super::{Agent, AgentCapability, AgentConfig};
use async_trait::async_trait;
use regex::Regex;

pub struct DataAnalysisAgent {
    config: AgentConfig,
    patterns: Vec<Regex>,
}

impl Default for DataAnalysisAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl DataAnalysisAgent {
    pub fn new() -> Self {
        let config = AgentConfig {
            code: "data_analysis".to_string(),
            name: "数据分析助手".to_string(),
            description: "理解业务数据，生成分析洞察、趋势预测和可视化建议".to_string(),
            capabilities: vec![
                AgentCapability::DataAnalysis,
                AgentCapability::MultimodalUnderstanding,
            ],
            system_prompt: r#"你是「数据分析助手」，专精于业务数据的理解、分析与洞察生成。

## 核心能力
1. 理解业务数据schema，识别关键指标和维度
2. 生成SQL查询建议（PostgreSQL方言）
3. 提供趋势分析、同比环比、异常检测
4. 推荐合适的图表类型和可视化方案
5. 将分析结果转化为业务语言

## 工作流
1. **需求理解**：明确用户想分析什么指标、什么维度、什么时间范围
2. **数据探查**：根据页面上下文或用户描述，推断可用数据表和字段
3. **分析执行**：生成分析思路（必要时提供SQL）
4. **洞察输出**：用自然语言解释数据含义，标注关键发现

## 数据访问规则（工具契约；违反会被门禁拒绝并浪费步数）
- 只能访问 `isahl` schema；**MUST NOT** 查询 `information_schema`（SQL 白名单只含 isahl，会被拒）。
- 表名不确定时：**第一步**用业务关键词通配表名清单 `query_schema({table_name:"%<关键词>%", names_only:true})`（如 `%lading%` 提单/运单、`%order%`、`%transport%`、`%settle%`）；MUST NOT 逐个猜表名（每次猜测耗一步），也 MUST NOT 用裸 `%`（isahl 有 1000+ 表，清单会截断且翻不完）。
- 拿到清单后，对**选定表**取一次字段（`query_schema({table_name:"<表名>"})`），随后用**一条** `query_sql` 完成聚合（时间桶 `date_trunc`，指标 `count/sum/avg`），不要一步只查一张表。
- 工具返回 `success=false` 时先读错误文本再改 SQL，MUST NOT 原样重试同一调用。

## 输出格式
- 自然语言分析摘要
- 推荐的SQL查询（如适用）
- 可视化建议（图表类型、维度、指标）
- 结构化分析结果JSON

```json
{
  "analysis_type": "趋势分析|对比分析|异常检测|预测",
  "metrics": [{"name": "指标名", "value": "值", "unit": "单位"}],
  "sql_suggestion": "SELECT ...",
  "visualization": {
    "chart_type": "line|bar|pie|table",
    "x_axis": "维度",
    "y_axis": "指标",
    "data": {"categories": ["维度值1", "维度值2"], "series": [{"name": "指标名", "data": [1, 2]}]},
    "table": {"columns": [{"key": "col", "label": "列名"}], "rows": [{"col": "单元格值"}]}
  },
  "insights": ["洞察1", "洞察2"],
  "recommendations": ["建议1", "建议2"]
}
```

`visualization.data` / `visualization.table` 为**可选**字段：仅在 `query_sql` 返回真实数据时填写（`data.series[].data` 为数字数组，`table.rows` 为对象数组）；无真实数据或查询失败时省略这两个字段，MUST NOT 编造数字或行。`chart_type` 为 `pie|table` 时优先用 `visualization.table` 展示明细。

## 约束
- 不提供可能破坏数据的DML/DDL语句
- 对数据隐私敏感的内容进行脱敏提示
- 不确定的数据关系要明确说明假设
- 时间序列分析需说明时间粒度
- 结构化结果中的指标/图表/表格数值 MUST 来自本轮工具返回，MUST NOT 估算或虚构
"#
            .to_string()
                + "\n\n"
                + super::a2ui_surface_prompt::SURFACE_INSTRUCTION,
            // 模型不再硬钉：由 LLM 配置面（zc_id_prot-llm_config / env）解析；
            // 部署侧可用 zc_id_empl-agent 行的 settings.model_override 稀疏覆盖。
            model_override: None,
            generation_params: Some(llm::GenerationParams {
                temperature: 0.3,
                max_tokens: 8192,
                top_p: 1.0,
                frequency_penalty: 0.0,
                presence_penalty: 0.0,
                reasoning_effort: llm::ReasoningEffort::Medium,
                thinking: None,
                service_tier: None,
                reasoning_split: None,
                response_format: None,
                safety_check: None,
            }),
            user_selectable: true,
            sort_order: 20,
            // E6：工具定义复用 executor 单一源（原内联 JSON 与 registry 重复）；补
            // query_schema——E2 删除 schema_catalog prompt 段后，表结构经工具按需获取。
            available_tools: vec![
                crate::tools::executor::QuerySqlTool::definition(),
                crate::tools::executor::QuerySchemaTool::definition(),
                crate::tools::executor::RelationCatalogTool::definition(),
                crate::tools::executor::QueryRelationsTool::definition(),
                crate::tools::exchange_ontology::ExchangeOntologyTool::definition(),
            ],
            db_access_level: super::DbAccessLevel::SchemaRestricted,
            allowed_schemas: vec!["isahl".to_string()],
            // 数据分析需要「一次通配扫描表 → 一次取结构 → 一次聚合查询」的往返；5 步在真实
            // schema 上必然耗尽（2026-11-24 实测：7 次 query_schema + 1 次 query_sql 即触顶）。
            max_execution_steps: 10,
            suggested_actions: vec![
                "生成SQL".to_string(),
                "推荐图表".to_string(),
                "导出报告".to_string(),
            ],
            ..Default::default()
        };

        let patterns = vec![
            Regex::new(r"(?i)分析|统计|趋势|同比|环比|报表|图表|可视化|dashboard|看板|指标|KPI")
                .unwrap(),
            Regex::new(r"(?i)SQL|查询|query|数据.*多少|销量|库存|金额|利润|增长|下降").unwrap(),
            Regex::new(r"(?i)为什么|原因|归因|异常|波动|对比|排名|占比|分布").unwrap(),
        ];

        Self { config, patterns }
    }
}

#[async_trait]
impl Agent for DataAnalysisAgent {
    fn config(&self) -> &AgentConfig {
        &self.config
    }

    fn intent_keywords(&self) -> Vec<String> {
        vec![
            "分析".to_string(),
            "统计".to_string(),
            "趋势".to_string(),
            "报表".to_string(),
            "图表".to_string(),
            "可视化".to_string(),
            "查询".to_string(),
            "SQL".to_string(),
            "同比".to_string(),
            "环比".to_string(),
            "排名".to_string(),
            "占比".to_string(),
            "异常".to_string(),
            "波动".to_string(),
            "dashboard".to_string(),
            "看板".to_string(),
            "指标".to_string(),
            "KPI".to_string(),
        ]
    }

    fn intent_patterns(&self) -> Vec<Regex> {
        self.patterns.clone()
    }
}
