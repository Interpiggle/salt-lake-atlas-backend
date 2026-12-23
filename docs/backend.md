# 盐湖城 WebGIS 后端

在项目根目录运行 `~/.cargo/bin/cargo run --release --locked`。服务默认监听 `127.0.0.1:8787`，默认读取 `data/`。可通过 `ATLAS_ADDR` 和 `ATLAS_DATA` 指定其他端口及数据目录。服务启动后将六个图层载入内存，并建立要素编号索引和 R 树。所有示例的坐标顺序均为 **经度、纬度**，单位为十进制度。缓冲距离、线长及周长以米为单位，面积以平方米为单位。

[网页交互与演示](web.md) · [制图规则、图框检查和出图示例](cartography.md) · [性能对照与缓存说明](performance.md)

## 与课件的对应关系

| 实验 | 本项目的后端实现 |
|---|---|
| 一、二　环境与地图服务 | Rust 服务启动、六层数据导入、REST 接口和按需缓存 XYZ 瓦片 |
| 三　地图与图层 | 图层元数据、按图层顺序绘制动态地图、分层瓦片，供地图与鹰眼控件调用 |
| 四、五　几何、图形与符号 | 点线面、圆和文字标注，可查询要素属性、指定样式并随地图打印 |
| 六　要素图层和专题图 | GeoJSON 要素、独立值、分级设色、点密度、等级符号及按比例尺显示图层 |
| 七　查询与分析 | 多图层关键词搜索、按字段查询、点击识别、空间关系、源要素缓冲和测量 |
| 八　地图打印 | PNG 与 JPG 地图、SVG 和单页 PDF，支持 A3、A4 横向与纵向、标题、比例尺和专题图例 |

接口供本课程设计的客户端调用。实验一、二中 ArcGIS Server 的安装、发布授权和 Manager 操作仍属于原课件的产品实践。

## 接口

| 方法 | 路径 | 返回内容 |
|---|---|---|
| GET | /api/layers | 图层名称与总数 |
| GET | /api/layers/{layer} | 图层范围、坐标系、实际几何类型、字段及类型 |
| GET | /api/layers/{layer}/features | 固定第一页 GeoJSON，等效于指定该图层并设 `limit:12000` 的查询。用 total 核对是否完整 |
| GET | /api/layers/{layer}/features/{id} | 单个 GeoJSON Feature |
| POST | /api/query | 按 operation 执行查询、识别、查找、统计或测量 |
| POST | /api/export.geojson | 下载查询命中的全部要素，支持字段裁剪和排序 |
| POST | /api/export.csv | 下载带 UTF-8 BOM 的完整属性表，点图层可附带坐标 |
| POST | /api/graphics | 将标注数组转换为带样式的 GeoJSON FeatureCollection |
| GET | /api/tiles/{layer}/{z}/{x}/{y}.png | 256 × 256 透明 PNG，XYZ 瓦片，级别 0–20 |
| POST | /api/elevation | 输入 1–512 个经纬度坐标，按原顺序返回估算海拔（米），超出高程数据范围时返回 null |
| GET | /api/terrain/{mode}/{z}/{x}/{y}.png | 按需绘制地形设色和山体阴影，mode 可选 day 或 night，256 × 256 像素，XYZ 级别 10–19 |
| POST | /api/map.png、/api/map.jpg | 按范围和图层顺序渲染 PNG 或 JPG，JPG 质量为 94 |
| POST | /api/overlay.png | 与 map.png 相同的绘图参数，背景透明。用 map-info 的 bbox 配准到网页地图 |
| POST | /api/legend | 返回屏幕比例尺下选中的专题样式、各类颜色和数量 |
| POST | /api/map-info | 返回屏幕实际范围、缩放级别、可见图层、标注位置、有效图例和选中总数 |
| POST | /api/print-info | 返回纸面图框信息、比例尺分母、地图栅格尺寸及纸面标注 |
| POST | /api/print.svg | 返回带标题、比例尺和数据来源的 SVG，内嵌地图 PNG |
| POST | /api/print.pdf | 单页 PDF，地图为无损栅格，文字、图例和比例尺为矢量 |
| POST | /api/coverage.json | 同一组目标的三档缓冲距离、全市覆盖率与分区频数 |
| POST | /api/coverage.svg | 以统一范围、色带和断点组合三幅覆盖率地图 |
| POST | /api/coverage.pdf | A4 纵向覆盖率对比图 |

POST 请求使用 JSON。无效参数返回 HTTP 400 和 `{"error":"原因"}`。独立图层或要素资源不存在时返回 404。请求体最大 65,536 字节，超过时返回 413。

图层名为 `boundary`（市界）、`places`（兴趣点）、`roads`（道路）、`parks`（公园）、`buildings`（建筑）、`tracts`（普查区）。每条记录的编号在本图层内唯一。普查区的 `POI_COUNT` 来自当前数据快照的空间相交计数。公园 `ACRES` 为原始属性，单位为英亩。

## 实例：从公园名称到分析成果

以下命令在项目根目录执行，服务地址假设为默认值。

```bash
curl -sS http://127.0.0.1:8787/api/query \
  --json '{"layer":"parks","q":"Liberty Park","fields":["name"],"returnGeometry":false}'

curl -sS http://127.0.0.1:8787/api/query \
  --json '{"layer":"places","source":{"layer":"parks","id":866},"meters":500,"limit":5}'

curl -fsS http://127.0.0.1:8787/api/print.pdf \
  --json @examples/liberty-park.json -o liberty-park.pdf
```

公园的编号由第一次查询取得。目前快照中 Liberty Park 的编号为 866。直接按公园面查询命中 20 个兴趣点，围绕整个面缓冲 500 米后命中 125 个。该距离表达地理邻近。导出示例以普查区为背景，完整显示公园及其 500 米缓冲区，用蓝色标出选中兴趣点。打印图例列出整个查询范围的命中数，缩放图框后仍可核对。

## 查询参数

默认 `operation` 为 `query`，默认目标图层为 `places`。单图层响应含 `type`、`features`、`total`、`categories`、`region`。其中 total 与 categories 统计所有匹配记录。features 默认返回前 100 条，limit 上限 12,000，offset 从 0 开始，默认按编号升序分页。`limit:0` 仅取计数。

- `q` 支持不区分大小写的子串匹配，字段为名称、类别、兴趣点地址及普查区 GEOID。可用 `searchFields:["name"]` 将搜索限定在指定的文本字段，设置 `contains:false` 要求整个字段值相等。指定字段须存在于每一个被搜索的图层中。`category` 是精确的类别筛选。
- `range:{"field":"ACRES","min":2,"max":10}` 对数值字段执行闭区间筛选。至少提供一端。空值不参与匹配。
- `ids:[866,821]` 选取给定编号。重复编号只取一次，空数组命中零条。可继续叠加关键词、数值或空间条件。
- `orderBy:{"field":"ACRES","direction":"desc"}` 先对全部命中要素排序，再分页。direction 支持 asc 和 desc，默认升序。空值排在最后，相同值按编号升序排列。
- `fields:["name","ACRES"]` 选择返回属性，始终保留 id。`returnGeometry:false` 返回 geometry 为 null 的要素。查询命中条件和计数不变。
- 每个请求可选一个空间条件：`bbox:[西,南,东,北]`、`polygon:[[经,纬],…]`、`center:[经,纬]` 加 `meters`、`vertices` 加 `meters`，或 `source:{"layer":"parks","id":866}`。source 使用完整源要素几何，叠加 meters 时对其做缓冲。
- `vertices` 默认生成沿线缓冲。设 `closed:true` 则生成面缓冲。距离 1–50,000 米，每次最多 512 个顶点。点缓冲以椭球正算构造 120 边形，线面缓冲采用以源几何中心为原点的局部等距方位投影。
- 默认 `relation:"intersects"`，包括跨界及接触。用 `"covered_by"` 要求目标要素完全位于范围内（含边界）。操作先按 R 树筛选，再用 GEOS 对真实几何判定。

| operation | 示例及行为 |
|---|---|
| find | `{"operation":"find","q":"Liberty","layers":["parks","places"]}`。分图层返回关键词结果 |
| identify | `{"operation":"identify","center":[-111.89,40.759],"meters":20,"layers":["roads","places"]}`。按指定点周边范围识别，默认容差 10 米。也可用 polygon 或 bbox 替换 center 和 meters 进行跨层范围识别 |
| buffers | `{"operation":"buffers","layer":"places","center":[-111.89,40.759],"distances":[300,500,800]}`。也可用 vertices 与 closed、或 source 替换 center。输入 2–8 个不同距离（1–50,000 米），返回按距离升序的 GeoJSON 面，每个面含 meters、AREA_M2、total 和 layer |
| nearest | `{"operation":"nearest","layer":"parks","center":[-111.89,40.759],"limit":3}`。返回最近三个公园，可指定 meters 限定搜索半径 |
| geometry | `{"operation":"geometry","source":{"layer":"parks","id":866},"meters":500}`。直接返回缓冲面 Feature、外包矩形和尺寸 |
| measure | `{"operation":"measure","vertices":[[-111.9,40.75],[-111.9,40.76]]}`。返回 meters，闭合面额外返回 square_meters |
| statistics | `{"operation":"statistics","layer":"parks","field":"ACRES","method":"quantile","classes":5}`。返回有效数、缺失数、总和、均值、极值及各级上限和数量 |

find 和 identify 若省略 layers，则查询六层。其 limit 和 offset 对每层独立生效，默认每层列出前 10 个，外层 total 为各层命中数之和。statistics 可使用空间范围、类别、关键词及数值过滤条件，统计所有命中记录。分类方法支持等距（equal_interval）、分位数（quantile）和自然断点（jenks），级数为 1–9。上界包含在该级。分位点重复时合并，相同值归入同级。自然断点按重复次数加权，最小化各级内部的离差平方和。

测距可加 `sampleCount`（2–512 的整数），返回从起点到终点按 WGS84 椭球累计距离等距分布的 `samples` 数组。元素为经度、纬度二元组，两端均保留。第 i 个采样点到起点的里程为 `i × meters / (sampleCount − 1)`，i 从 0 开始。该参数仅用于非闭合路径。测距接口只负责采样点位置与椭球距离。将采样数组提交至 `POST /api/elevation`，Rust 服务会在本地 3DEP 栅格中做双线性插值。例如 `[[-111.883,40.7585],[0,0]]` 返回约 `[1299.3963,null]`。

仅在勾选「地形」后，地图请求 `GET /api/terrain/{mode}/{z}/{x}/{y}.png`。服务用海拔连续设色，按西北向、45° 高度角计算山体阴影。明暗模式使用各自的色带和缓存键。瓦片之外的邻近高程参与坡度计算，数据覆盖范围外保持透明。网页在 14 级以上复用 14 级地形瓦片。坐标和剖面只读取数值，不触发地形图像绘制。

```bash
curl -fsS http://127.0.0.1:8787/api/query --json '{"operation":"measure","vertices":[[-111.89,40.76],[-111.84,40.76],[-111.83,40.80]],"sampleCount":4}'
```

`statistics` 还返回 median 和总体标准差 stdDev。加上 `"groupBy":"category"` 后，groups 数组逐类给出 value、total 和独立统计结果。分组字段可为文本或数值，缺失的分组键归入 null。统计字段的空值计入 missing。

```bash
curl -fsS http://127.0.0.1:8787/api/query \
  --json '{"operation":"statistics","layer":"parks","field":"ACRES","groupBy":"category","method":"jenks","classes":4}'
```

最近邻按点击位置到要素实际几何的距离排序。默认返回前 5 条，同距离按编号升序。每个 Feature 额外返回 distanceMeters 和 nearestPoint，后者为最近点经纬度。对线段沿经纬度线性插值，搜索使 WGS84 椭球距离最小的位置。面内及边界距离为 0，面内洞参与最近距离计算。可叠加 q、category、ids、range、fields、returnGeometry 和分页参数。可选 meters 为 1–50,000 米。total 和 categories 统计整个搜索半径内的命中要素，省略半径时使用所有符合属性条件的记录。

`geometry` 可接收 bbox、polygon、center 加 meters、vertices 或 source。vertices 和 source 支持直接返回原几何或指定 meters 生成缓冲面。返回的 AREA_M2 为平方米，PERIMETER_M 和 LENGTH_M 为米。图形可直接作为 GeoJSON 图层展示。

## 分区统计与叠加分析

在查询或地图请求中传入 `analysis` 定义即可生成临时分析图层。查询接口自动使用该层。地图请求需要将 `"analysis"` 写入 layers，专题图的 theme.layer 也可设为 analysis。分析图层保留分区的原编号与属性，支持查询、排序、分级、导出和打印。

例如，按普查区分析市界内公园的 500 米缓冲覆盖。在项目根目录执行以下命令。

```bash
curl -fsS http://127.0.0.1:8787/api/query --json @examples/park-coverage.json
curl -fsS http://127.0.0.1:8787/api/export.csv --json @examples/park-coverage.json -o coverage.csv
curl -fsS http://127.0.0.1:8787/api/export.geojson --json @examples/park-coverage.json -o coverage.geojson
curl -fsS http://127.0.0.1:8787/api/legend --json @examples/park-coverage-map.json
curl -fsS http://127.0.0.1:8787/api/print.pdf --json @examples/park-coverage-map.json -o coverage.pdf
```

[查询与导出参数](../examples/park-coverage.json) 按覆盖率升序给出 67 个市界内分区。[制图参数](../examples/park-coverage-map.json) 使用相同分析定义，按自然断点分成五级。图例的 upperInclusive 保留原始精度，文字标签根据相邻断点的差异自动选择小数位数。

### 输入与指标

zones 指定面分区，targets 指定被统计的目标。两者各自可使用 layer、ids、q、category、range 和空间查询条件。过滤条件决定哪些源要素参与计算。需要直接以绘制范围作为分区时，用 zones.region 传入一组 geometry 参数。例如，以下请求统计自由公园 500 米范围内的道路长度。

```json
{
  "analysis": {
    "zones": {"region": {"source": {"layer": "parks", "id": 866}, "meters": 500}},
    "targets": {"layer": "roads"},
    "metric": "length",
    "valueField": "SPEED_LMT"
  },
  "returnGeometry": false
}
```

| metric | 计算口径 | 附加字段 |
|---|---|---|
| count | 每个相交目标在同一分区内计一次，接触边界也计入 | ZONE_M2、MATCH_COUNT、COUNT_KM2 |
| length | 线状目标与分区求交，只测区内部分 | LENGTH_M 为总米数，KM_KM2 为每平方公里的道路千米数 |
| coverage | 先合并面或缓冲区，再与分区裁剪，重叠处只计一次 | COVER_M2、GAP_M2、COVER_PCT |

所有指标均含分区面积 ZONE_M2、命中数 MATCH_COUNT 和每平方公里命中数 COUNT_KM2。跨区对象在每个相交分区内分别计数。目标与分区相切时可能计入 MATCH_COUNT，同时贡献零长度或零面积。

可选的 valueField 必须是目标图层的数值字段。每个命中目标的原始属性参与一次统计。VALUE_N、VALUE_MISSING、VALUE_SUM、VALUE_MEAN、VALUE_MIN、VALUE_MAX 分别给出有效数、缺失数、总和、均值及极值。空样本总和为零，均值和极值为 null。

coverage 可指定 1–50,000 米的 bufferMeters，对每个目标分别生成缓冲。点、线目标计算覆盖率时必须指定此参数。输出 geometry 默认为 zones，保留原分区面和零覆盖记录。covered 和 uncovered 分别输出覆盖面与空白面，自动略过空几何，属性仍对应完整分区。缓冲使用以每个源要素为中心的局部等距方位投影，每个象限采用 30 段圆弧。叠加在经纬度坐标下进行，面积按 WGS84 椭球计算，并对长边插值以减小裁剪引入的误差。

### 全市统计与解释

```bash
curl -fsS http://127.0.0.1:8787/api/query \
  --json '{"analysis":{"zones":{"layer":"boundary"},"targets":{"layer":"parks"},"metric":"coverage","bufferMeters":500},"returnGeometry":false}'
```

本次数据快照中，147 个公园缓冲区合并后覆盖市内约 82.80 平方公里。市界面积约 291.84 平方公里，对应覆盖率约 28.37%。全市比例用市界直接计算。每个普查区按其在市界内的面积作分母，市界边缘的分区可能只剩很小一部分。比较各区时可同时查看 ZONE_M2 和 GAP_M2。结果描述现有市内公园数据的直线距离覆盖，步行时间和人口受益比例需要另外的数据。

调整上述请求中的 bufferMeters 即可做距离敏感性分析。以下数值可用于导入数据后对照。全覆盖和零覆盖的分区数使用 tracts 计算，面积和覆盖率使用 boundary 计算。

| 缓冲距离 | 市界内覆盖面积（平方公里） | 全市覆盖率 | 全覆盖分区数 | 零覆盖分区数 |
|---|---:|---:|---:|---:|
| 原公园面，省略 bufferMeters | 6.15 | 2.11% | 0 | 16 |
| 300 米 | 51.71 | 17.72% | 1 | 9 |
| 500 米 | 82.80 | 28.37% | 6 | 8 |
| 800 米 | 110.59 | 37.89% | 36 | 5 |

### 下载与复用

导出接口接收普通单图层查询或 analysis 查询。省略 limit、offset 后一次导出全部匹配要素，保留 orderBy 及 fields。CSV 默认附加点图层的 longitude 和 latitude，设置 returnGeometry 为 false 可只取属性。GeoJSON 可直接加载到 QGIS，坐标系为 EPSG:4326。字段选择始终保留 id。

HTTP 服务在当前数据快照内复用最近 8 份分析结果，多个并发请求可以共用一次计算。超过 1,000 条或 200,000 个坐标的结果在本次响应后释放。缓存键来自完整的 analysis 参数，翻页和切换输出格式可复用同一结果。重启服务时重新加载源数据。

## 绘图、专题图与输出

地图请求必须指定 bbox 和 layers。图层按数组顺序自底向上绘制，地图投影为 Web Mercator。当范围与图框宽高比不一致时，补足视野以显示整个范围。地图 PNG 默认 1200 × 800 像素，宽高分别允许 64–2400。打印支持 custom、a3_landscape、a3_portrait、a4_landscape、a4_portrait 布局。A3 和 A4 使用预设纸张尺寸，可用 author 设置制图署名。

`selection` 接受完整单图层筛选条件，绘制分析范围和匹配对象。分页及返回字段裁剪选项不适用于出图。`theme` 接受 layer、field、method 和 classes。unique 使用文本类别，按出现频率取前 K 类，其余有效类别归入“其他”，缺失值单列为“无数据”。数值分级支持 equal_interval、quantile、jenks 和 fixed，固定分级用 breaks 传入各级上限。可用 theme.title 设置打印图例标题。专题采用整个源图层计算分级，平移视野后图例仍可比较。PNG、SVG、PDF 和图例服务使用同一配色。标注参数和查询条件可参见 [打印请求示例](../examples/liberty-park.json)。

### 实验六的专题图参数

同一组 theme 参数可用于地图、图例和打印。例如，以下请求中每个点代表 10 个兴趣点。服务按普查区分别四舍五入后布点，在同一要素内保持点位稳定，并避开多边形内洞。点的位置仅用于表达统计密度。查询真实设施坐标请使用 places 图层。图例中的 dotCount 是全图点数，各类的 count 是源要素数。

```json
{
  "bbox": [-112.102, 40.699, -111.740, 40.854],
  "layers": ["tracts", "roads"],
  "theme": {"layer":"tracts","field":"POI_COUNT","method":"dot_density","dotValue":10},
  "visibility": {"roads":{"minZoom":13}}
}
```

- `dot_density` 使用非负数值面字段，dotValue 为一个点代表的数量。全图上限为 100,000 点。
- `graduated` 将数值按分位数分级，圆面积随等级等步增加，较小的圆优先显示在上层。可用 `"classes":5` 指定级数。圆心取要素的内部代表点。图例返回各级半径（像素）、分界值和要素数。
- `visibility` 按图层指定 minZoom、maxZoom 或两者，端点均含在内。级别由实际图框按 Web Mercator 的 256 像素 XYZ 标准连续计算。此参数控制动态地图和打印中的数据图层。用户标注和选中要素独立绘制。

`POST /api/graphics` 的请求体是数组。同样的数组可放入地图请求的 graphics 字段。支持以下五种几何和标注形式。

```json
[
  {"kind":"point","position":[-111.89,40.759]},
  {"kind":"line","vertices":[[-111.90,40.75],[-111.89,40.76]]},
  {"kind":"polygon","vertices":[[-111.90,40.75],[-111.89,40.75],[-111.89,40.76]]},
  {"kind":"circle","center":[-111.89,40.759],"meters":500},
  {"kind":"text","position":[-111.89,40.759],"text":"市中心","style":{"color":[30,64,94],"size":16}}
]
```

标绘可以带 attributes 字段，最多 12 个自定义属性。样式的 marker 支持 circle、square、diamond、triangle 和 cross。stroke 支持 solid、dash、dot 和 dashdot。fill 支持 solid、none、hatch、cross、horizontal、vertical 和 dots。outline 指定轮廓 RGB，angle 指定文字顺时针角度，范围从 −360° 到 360°。

一次最多传入 64 个标注。style 的 color 为 RGB 三通道，width 为描边宽度（0.5–16 像素），size 为点直径或字号（1–64 像素）。标注随请求生效，需要留存时保存返回的 GeoJSON 或原始地图请求。中文打印需系统可用的中文字体，本机使用 Noto Sans CJK SC。

## 用原始数据重建

```bash
~/.cargo/bin/cargo build --release --locked --features import --bin prepare-atlas
target/release/prepare-atlas ~/Downloads ./data-rebuilt
ATLAS_DATA=./data-rebuilt ATLAS_ADDR=127.0.0.1:8788 target/release/salt-lake-atlas
```

Rust 导入工具需要五份 UGRC GeoPackage 和犹他州 TIGER GeoPackage 压缩包。首次从源码构建静态 GEOS 需要 CMake 和 C/C++ 编译器。导入器以只读方式打开 GeoPackage，校验图层与要素坐标系，在临时目录里完成裁剪和转换，六层都成功后一次性发布到指定的新目录。输出含六份 NDJSON 和记录各层数量的 manifest.json。市界、道路、建筑、公园、兴趣点原始坐标系为 EPSG:3857。TIGER 为 NAD83，在本研究区使用与参考流程一致的零偏移变换。已有 `data/` 可直接用于首次运行。

## 回归检查

```bash
~/.cargo/bin/cargo test --release --all-features --locked
python scripts/check_service.py --seconds 60
python scripts/check_delivery.py
python scripts/check_print.py
python scripts/check_pdf.py
.venv/bin/python scripts/check_cartography.py
.venv/bin/python scripts/check_analysis.py
.venv/bin/python scripts/check_overlay.py
.venv/bin/python scripts/check_spatial.py http://127.0.0.1:8787 128
```

check_delivery.py 使用 Pillow 校验瓦片接缝、HTTP 缓存与压缩。check_print.py 用标准库核对纸张、比例尺和系列图。check_pdf.py 使用 Pillow 和 Poppler 校验 PDF 内嵌图、文字和版面。后四项需要 Shapely、NumPy 和 pyproj。check_cartography.py 独立检查标注框是否落在源面内，核对地面分辨率和跨距离分级。check_overlay.py 使用更密的缓冲圆弧、独立投影和几何求交，对照覆盖率、道路长度、计数、最近位置与分页。它还对比查询、CSV 与 GeoJSON 中的属性，并验证自然断点、图例和分组统计。可通过 `--base` 和 `--data` 指定服务地址及重建后的输入目录。空间对照程序读取项目数据，通过 GEOS 独立计算候选范围的标识集合、数量、类别与分页；分析检查涵盖源要素缓冲、测量方向、分级、图例与文件导出。并发检查对同一份静态数据验证响应稳定性，其耗时为本机观测值。
