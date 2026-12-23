# 盐湖城 WebGIS 制图与打印

这套 Rust 模块把空间分析、地图表达和纸面布局分开。同一份查询可以换图例、调整标注、导出成果。[交互网页](web.md)使用 Leaflet 组织图层，专题叠加、图例、纸面预览和文件下载均调用同一套 Rust 服务。纸面采用独立的制图样式，浏览器底图纹理、界面控件和高程剖面不会进入图框。下列示例可直接调用本地 HTTP 服务。

## 在自己的 Rust 程序中复用

[离线出图示例](../examples/atlas_export.rs) 展示了从 `open` 加载数据到 `render::pdf` 打印地图的完整调用。三联图使用 `SeriesRequest::calculate`，可传入普通的 `analyze` 函数调用，也可在服务层复用同一数据快照的分析结果。示例中的请求用 `include_str!` 嵌入程序，调整参数后重新构建即可。

```bash
cargo run --release --locked --example atlas_export -- ./atlas-demo
```

示例只创建新目录。目录中包含三份 PDF 和一份统计 JSON。使用当前数据时，三个页面在 Poppler 按长边 1123 像素渲染后均与 HTTP 接口生成的页面逐像素一致。

## 从 HTTP 接口出图

在项目根目录运行 `cargo run --release --locked`，另开终端执行以下命令。

```bash
base=http://127.0.0.1:8787/api
mkdir -p output/pdf
curl -fsS "$base/coverage.json" --json @examples/park-distances.json -o output/park-distances.json
curl -fsS "$base/coverage.pdf" --json @examples/park-distances.json -o output/pdf/park-distances.pdf
curl -fsS "$base/print.pdf" --json @examples/coverage-comparison.json -o output/pdf/park-coverage.pdf
curl -fsS "$base/print.pdf" --json @examples/street-atlas.json -o output/pdf/street-atlas.pdf
curl -fsS "$base/map-info" --json @examples/multiscale.json
```

| 需要解决的问题 | 请求文件 | 合适的地图表达 |
|---|---|---|
| 距离改变后，公园覆盖多少市内面积 | [三档距离](../examples/park-distances.json) | 三幅图共用边界、比例尺、分级上限和色带，全市比例与分区数量并列 |
| 500 米范围内哪些区覆盖较低 | [单幅覆盖率](../examples/coverage-comparison.json) | 按面积比设色，零覆盖单列，面积较大的区优先标百分数 |
| 自由公园周边有哪些道路和设施 | [街区详图](../examples/street-atlas.json) | 公园名、路名、兴趣点依次放置，建筑退到背景 |
| 怎样在全市和街区之间切换表达 | [分尺度专题](../examples/multiscale.json) | 全市按数量等级画圆，放大后以点密度示意数量分布 |

## 读图时先看分母

三档距离示例使用市界内的 147 个公园。缓冲从公园面向外扩展，包含原面，重叠部分只计一次。市级结果以市界为分区直接计算。分区图以各普查区落在市界内的部分为分母。市界把部分普查区切成很小的片段，因此各区百分比的简单平均不能代表全市覆盖率。应同时查看面积字段 `ZONE_M2` 和未覆盖面积 `GAP_M2`。

| 距离 | 市内覆盖面积 | 全市面积覆盖率 | 全覆盖区数 | 零覆盖区数 |
|---:|---:|---:|---:|---:|
| 300 m | 51.71 km² | 17.72% | 1 | 9 |
| 500 m | 82.80 km² | 28.37% | 6 | 8 |
| 800 m | 110.59 km² | 37.89% | 36 | 5 |

结果仅描述现有市内公园的直线距离覆盖。市外设施、实际入口、道路连通性和居住人口均未纳入。最后一档 `(80, 100]` 包含接近全覆盖的分区，精确的全覆盖数量另由 `GAP_M2 = 0` 计算。

`POST /api/coverage.json`、`/api/coverage.svg` 和 `/api/coverage.pdf` 使用以下同一份请求。可替换目标图层或加上 `category`、`ids`、`range` 等条件。切换对象时也要更新标题。每一组分区按同一批目标计算。

```json
{
  "targets": {"layer": "parks"},
  "distances": [300, 500, 800],
  "title": "公园缓冲区覆盖率随距离的变化",
  "palette": "teal",
  "dpi": 192
}
```

- `distances` 恰好三个递增整数，单位为米，范围为 1–50,000。标题为 1–32 个字符，署名 `author` 最长 32 个字符。系列图使用 A4 纵向，默认 192 DPI。
- JSON 中 `cityM2` 为市界面积，`targetCount` 和 `zoneCount` 为参与的目标与分区数量。每个 `panels` 元素含 `meters`、`areaM2`、`coveragePct`、`fullZones`、`zeroZones` 和 `counts`。频数按 `upperInclusive`、`labels`、`colors` 的相同下标读取。
- 需要逐区原始记录或自定义距离时使用 [分区查询](../examples/park-coverage.json)，通过 `/api/export.csv` 或 `/api/export.geojson` 导出。

## 数值、类别和符号

比较不同时期、距离或对象时要让同一个颜色始终代表同一个范围。以下参数放在地图请求的 `theme` 内。

```json
{
  "layer": "analysis",
  "field": "COVER_PCT",
  "method": "fixed",
  "breaks": [0, 20, 40, 60, 80, 100],
  "palette": "teal",
  "title": "市界内各普查区的面积覆盖率（%）"
}
```

- `fixed` 使用 1–9 个严格递增的上限，必须涵盖最大值，省略 `classes`。上界属于本级，空级也保留。对非负覆盖率，第一档单独表达零值。数值色带有 `teal`、`blue`、`amber`，`reverse: true` 反转顺序。图例的 `upperInclusive` 保留计算精度。
- 仅探索单个分布时可选等距、分位数或自然断点。分级基于整个专题图层，平移不会重新划分。比较面积差异较大的行政单元时，优先使用覆盖率或单位面积数量。
- `unique` 用不同色相区分类别，频次靠后的有效类别归入“其他”，缺失值单列为“无数据”。`graduated` 采用分位数等级，圆面积随等级等步增加。圆大小不能直接换算为数量倍数。
- `dot_density` 的点落在相应分区内，随同一数据请求保持稳定。点位用于示意数量密度。要定位真实设施，应查询 `places`。
- 可在基础 `theme` 外设置最多 8 个 `scaleThemes` 条目，每项包含 `minZoom` 和完整 `theme`，必须指向同一图层。切换点在 (0, 24] 内严格递增。达到阈值后采用最后一个符合条件的样式。

## 比例尺与标注取舍

`layers` 从底向上绘制。全市图可以先画分析面，最后叠加市界。街区图可用公园、建筑、道路、兴趣点的顺序。选择范围、选中对象和手动图形单独叠加。

`detail` 默认 `full`。选择 `adaptive` 时，后端按图框的实际连续缩放级别控制背景密度。下表是该项目的显示约定。道路用数据中的限速字段近似区分视觉层级，不代表官方道路等级。

| 背景对象 | 开始显示的缩放级别 |
|---|---:|
| 道路，SPEED_LMT ≥ 50 | 全部 |
| 道路，30 ≤ SPEED_LMT < 50 | 11 |
| 道路，SPEED_LMT < 30 或缺失 | 12.5 |
| 兴趣点 | 13 |
| 建筑 | 14 |

`visibility` 中显式指定的图层按自身的 `minZoom` 和 `maxZoom` 展示，端点包含在内。专题层也保留完整细节。图层隐藏只改变绘图，查询、统计和导出仍按原始条件计算。单层 XYZ 瓦片始终保留该层内容。网页浏览时，普通建筑图层在 14 级及以上加载瓦片，地标和街道名按比例尺与碰撞检测取舍。

自动标注由 `labels` 数组控制。规则从前到后处理，先为手动文字和点符号留空间。道路使用可见线段的方向，面标注考虑内洞与边界，点标注尝试多个方向。文字框过大或与高优先级文字冲突时跳过本条。覆盖率接近端点时，整数标注用 `<1%` 或 `>99%` 提醒读者存在小数。

| 参数 | 含义 |
|---|---|
| layer、field | 图层须包含在 layers 中。field 默认 name，支持文本和数值 |
| priorityField | 数值字段按降序优先，兴趣点还要兼顾不同网格 |
| size、color | 默认 12 个逻辑像素，允许 9–32。可指定 RGB 三元组，省略时按面色选择字色并加描边 |
| limit | 每条规则默认 36，范围 1–128。最多 8 条规则，全图最多 256 条自动标注 |
| minZoom、maxZoom | 限定标注显示级别，范围 0–24 |
| decimals、suffix | 数值保留 0–6 位小数，后缀最长 12 个字符 |

## 接入屏幕和纸面

同一份地图 JSON 可交给 `/api/map.png` 和 `/api/map-info`，也可交给 `/api/print.svg`、`/api/print.pdf` 和 `/api/print-info`。均为 POST 请求。先取对应的 info 可在客户端放置图例、核对标注，无需先生成整张图片。

1. 用返回的 `bbox` 配准图像。请求范围与图框长宽比不同时，服务向外补足视野。坐标按经纬度排列，数据范围使用 EPSG:4326，图框使用 EPSG:3857。
2. 读取 `visibleLayers`、`legend`、`selectedCount` 和 `labels`。标注的 `x`、`y`、`bounds` 以图框左上角为原点，单位为逻辑像素，`angle` 为度。隐藏的专题层在 info 中返回空图例。`/api/legend` 则可独立查询屏幕级别的专题配置。
3. 纸面会为标题、图例、方位和来源留出空间，缩放级别可能与屏幕不同。用 `page.mapX` 和 `page.mapY` 把图框坐标移到纸面。按 `page.rasterWidth` 与 `page.rasterHeight` 核对输出像素。
4. `metersPerPixel` 依据图框中心纬线和 WGS84 椭球计算。纸面近似比例尺分母为 `metersPerPixel × 96 / 0.0254`，按实际尺寸打印时有效。启用 `coordinates: true` 添加经纬度刻度。比例尺单位 `scaleUnit` 可选 `metric` 或 `imperial`。
5. 普通打印默认 96 DPI，允许 96–300 DPI，每个图框最多 1,800 万像素。增大 DPI 仅提升地图栅格采样密度。图例、标注、标题和比例尺保留矢量表达。中文环境请安装 Noto Sans CJK SC。标题最多 100 字，副标题 `subtitle` 最多 140 字，署名最多 100 字，过长的辅助文字可能省略尾部。

更多查询条件、布局枚举和原始数据见[接口文档](backend.md)。复测方法见[性能与验证](performance.md)。
