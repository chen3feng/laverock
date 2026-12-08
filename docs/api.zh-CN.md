# HTTP API

[English](api.md) | 中文 · [← 文档](index.zh-CN.md)

服务端提供一套 REST 接口，界面用到的功能都能通过它完成；另外还提供 OpenAI
兼容接口，现成的 TTS 客户端无需改动即可接入。Base URL 为
`http://127.0.0.1:8787`（修改地址与端口见 [配置](configuration.zh-CN.md)）。

来自回环地址的请求受信任，不需要任何凭证。[手机遥控](remote.zh-CN.md) 使用的
局域网监听则需要设备令牌（`Authorization: Bearer …` 或 `laverock_device`
Cookie）；以下均指回环监听。

## 接口索引

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/health` | 服务状态，含是否找到 `ffmpeg` |
| GET | `/api/engines` | 已注册引擎、默认参数与运行状态 |
| POST | `/api/engines/:id/synthesize` | 语音、音乐或音效合成 |
| POST | `/api/engines/:id/convert` | 变声 |
| POST | `/api/engines/:id/unload` · `/api/engines/unload` | 释放一个或全部已加载模型 |
| GET | `/api/update` | 是否有新版本 |
| GET | `/api/jobs/:id` · `/events` · `/files/:name` | 后台任务状态、事件与产物 |
| POST | `/api/jobs/:id/cancel` | 请求停止任务 |
| GET/POST | `/api/profiles` | 已保存声音 |
| POST/PUT/DELETE | `/api/profiles/:id` | 编辑或删除声音 |
| POST | `/api/profiles/:id/captures` | 替换声音背后的素材 |
| GET | `/api/profiles/:id/audio` | 引擎实际会收到的参考音频 |
| GET | `/api/profiles/:id/export` · POST `/api/profiles/export` · `/api/profiles/import` | 声音归档 |
| GET/POST | `/api/captures` | 素材库 |
| POST/DELETE | `/api/captures/:id` | 编辑或删除素材 |
| GET | `/api/captures/:id/audio` | 素材音频（原声或处理后） |
| POST | `/api/captures/:id/enhance` · `/api/captures/:id/transcribe` | 清理或重新转写素材 |
| GET | `/api/captures/:id/subtitles` | 素材的时间轴字幕 |
| POST | `/api/captures/dedupe` | 删除字节相同的素材 |
| GET/DELETE | `/api/history` · `/api/history/:id` | 生成与转写历史 |
| GET | `/api/history/:id/audio` · `/input` · `/text` · `/segments` · `/subtitles` | 单条历史的媒体与文本 |
| POST/DELETE | `/api/history/:id/effects` | 应用或回退后期效果 |
| GET | `/api/effects` · `/api/effects/presets` | 效果目录与已保存预设 |
| GET/POST | `/api/effects/presets` · PUT/DELETE `/api/effects/presets/:id` | 管理预设 |
| POST | `/api/effects/preview` | 对上传音频渲染一条效果链 |
| GET | `/api/tools` · POST `/api/tools/enhance` | 降噪与分轨 |
| POST | `/api/audio/mp3` | WAV → MP3 |
| POST | `/api/transcribe` · `/details` · `/stream` · `/subtitles` | 语音识别 |
| GET/POST | `/api/projects` | 字幕项目 |
| GET/PATCH/DELETE | `/api/projects/:id` | 单个字幕项目 |
| GET | `/api/projects/:id/source` · `/media` | 项目的音轨或原始媒体 |
| POST | `/api/projects/:id/transcribe` · `/synthesize` · `/mix` · `/export` | 项目任务 |
| GET | `/api/projects/:id/segments/:segment/audio` | 单段配音音频 |
| GET | `/api/projects/:id/files/:name` · `/subtitles` | 导出文件与字幕下载 |
| GET/POST | `/api/audiobooks` | 有声书库 |
| POST | `/api/audiobooks/parse` | 把纯文本拆成章节与段落 |
| POST | `/api/audiobooks/import` | 从文本型 PDF 提取文字并拆成章节 |
| GET/PATCH/DELETE | `/api/audiobooks/:id` | 单本有声书 |
| POST | `/api/audiobooks/:id/synthesize` · `/preview` · `/export` | 有声书任务 |
| GET | `/api/audiobooks/:id/segments/:segment/audio` · `/files/:name` | 段落音频与导出 |
| GET | `/api/session` · POST `/api/pair/start` · `/api/pair/claim` | 配对状态与配对码 |
| GET/DELETE | `/api/devices` · `/api/devices/:id` | 已配对手机 |
| GET/POST | `/api/settings/lan` · `/api/settings` | 局域网监听与机器设置 |
| GET | `/api/models` · POST `/api/models/:id/install` · `/api/models/reload` | 模型目录与安装 |
| GET | `/api/system` | 服务内存与常驻进程 |

## 合成

`POST /api/engines/:id/synthesize` 使用 multipart。引擎 id 即[模型目录](models.zh-CN.md#目录)
中的模型目录名。

| 字段 | 含义 |
| --- | --- |
| `text` | 必填；要朗读的文本，音乐时是风格描述 |
| `profile_id` | 已保存声音；优先于上传的参考音频 |
| `prompt` + `prompt_text` | 临时参考 WAV 及其文字稿 |
| `audio` | 音乐编辑路由与 Stable Audio 条件生成使用的源歌曲 |
| `samples` | 候选项数量，1–4 |
| `effects` | 内联效果链 JSON |
| `effect_preset` | 已保存预设 id；显式效果链优先 |
| `pronounce` | 每字段一条 `原文 => 替换`，可重复 |
| `ignore_global_pronounce` | `1` 表示本次跳过设置页的全局表 |
| 任意清单参数 | `speed`、`num_steps`、`seed`、`task_route` 等 |

默认返回 WAV；带 `x-laverock-stream: 1` 时返回 Server-Sent Events
（`stage`、`steps`、`wav`、`error`）。加 `x-laverock-job: 1` 则立即返回
`202 {"job_id": "…"}`，在后台运行。

请求级发音表与全局表合并：先全局，再请求条目；同一「原文」以请求条目为准。
`pronounce` 字段按 `原文 => 替换` 解析，以 `#` 开头的行会被忽略。`text` 中也
支持内联标注（`都{dū}城`）。只有引擎看到替换后的文本；历史与结果卡片保留原文，
并剥离内联标注。详见[发音](models.zh-CN.md#发音)。

### 音乐

音乐引擎使用同一接口。清单为 ACE-Step 提供 `task_route`（`text2music`、
`cover`、`cover-nofsq`、`repaint`、`complete`、`lego`、`extract`），为
Stable Audio 提供 `audio_input_kind`（`none`、`init_audio`、
`inpaint_audio`）。除 `text2music` 外都需要 `audio` 字段。路由相关控件
（`track_name`、`repainting_start`、`repainting_end`、`repaint_mode`、
`repaint_strength`、`audio_cover_strength`、`cover_noise_strength`、
`init_noise_level`、局部重绘掩码时间）与界面使用同一份清单校验。音乐结果是
立体声，并在历史中记录所用路由。

### 流式

`x-laverock-stream: 1` 会把响应变成 Server-Sent Events。再加
`stream_audio=1`，服务端会按句合成并逐段下发：

```text
event: audio
data: {"i":0,"sr":24000,"ch":1,"wav":"<base64 WAV>"}
```

每个分片都是完整 WAV，客户端可以在下一句还在生成时解码并排期播放。引擎没有
长文本策略时，服务端按句子边界（约 100 字符）切分；有策略的引擎流式下发自己
的分段。运行结束时完整音频仍作为最后一个 `wav` 帧下发，并只写入一次历史。
流式只对单个候选项（`samples=1`）和语音生效；音乐与多候选项请求会忽略该字段。

每个完成的分片在流式下发前会写入 `data/synth-cache/`。如果客户端断开、任务被
取消或进程崩溃，再次发送相同请求（相同引擎、文本、声音与参数）会复用已完成
分片并从下一句继续；`stage` 事件会报告续用了多少段。成功完成的运行会删除分片。

## 变声

`POST /api/engines/:id/convert` 把一段现成录音转换成目标音色，同时保留内容与
节奏。multipart 字段为 `audio`（源 WAV）加 `profile_id` 或 `prompt`（参考
WAV），以及模型声明的引擎参数，返回转换后的 WAV：

```sh
curl -X POST http://127.0.0.1:8787/api/engines/seed-vc/convert \
  -F audio=@source.wav \
  -F profile_id=p1793075127-c66c \
  -F route=v2_vc \
  -o converted.wav
```

只有任务为 `vc` 或 `svc` 的引擎接受该路由；语音合成引擎返回 `400`。源音频至少
0.5 秒，最大 200 MB。加 `x-laverock-job: 1` 会变成后台任务，产物为
`converted.wav`，照常产生 `stage`/`progress`/`audio` 事件。

通用 audio.cpp 模型的参数来自模型自己的 `model_spec.json` 而非应用代码：
`options.request` 会在界面渲染并在服务端校验（未知名称与越界值会被拒绝），
解析后的值以 `--request-option` 或等价的 `request.options` 传给 audio.cpp。
因此新增一个 audio.cpp 模型只需要清单和规格文件。

## 转写

四个 `/api/transcribe*` 接口都接受 `?model=<id>` 选择已安装模型（SenseVoice、
FireRedASR2 CTC/AED、Qwen3-ASR）；省略时使用最后安装的模型。`GET /api/models`
会列出它们及其 `engine_id`。

| 接口 | 响应 |
| --- | --- |
| `POST /api/transcribe` | `{text}` |
| `POST /api/transcribe/details` | `{text, segments: [{start, end, text}], language, duration}`；写入历史 |
| `POST /api/transcribe/stream` | SSE：每完成一段发 `segment`，最后发 `done` |
| `POST /api/transcribe/subtitles?format=srt\|vtt` | 可下载的字幕文件 |

都接收 multipart `audio`（WAV）。普通与流式接口带 `record=1` 时同时写入历史。

时间轴来自模型的词级时间戳；服务端会聚合成句级分段。没有词级时间戳的模型退化
为按停顿切分。`POST /api/captures/:id/transcribe` 会把文字和时间轴一起存入素材，
手动修改文字稿会清除时间轴，因为两者不再匹配。时间轴单位是距片段起点的秒数。

## 素材库

一条**素材**是一次录音或上传。`GET /api/captures` 返回素材及其文字稿、质量
提示与重复指针。

| 接口 | 含义 |
| --- | --- |
| `POST /api/captures` | multipart `audio`（WAV），可选 `name`、`prompt_text`、`enhance`（`denoise`、`vocals`、`both`）→ 新素材 |
| `POST /api/captures/:id` | multipart `name` / `prompt_text` → 编辑素材 |
| `GET /api/captures/:id/audio` | 素材音频（`?original=1` 返回未处理的上传） |
| `POST /api/captures/:id/enhance` | JSON `{mode}` → 从原始录音重新处理，`off` 撤回 |
| `GET /api/enhance` | 已安装的清理阶段 → `{denoise, vocals}` |
| `POST /api/captures/:id/transcribe` | 重新识别该素材 |
| `GET /api/captures/:id/subtitles?format=srt\|vtt` | 素材时间轴字幕文件 |
| `DELETE /api/captures/:id` | 删除素材（同时从使用它的声音中移除） |
| `POST /api/captures/dedupe` | 删除字节相同的素材，重指声音 → `{removed}` |

人声增强模型是可选组件；`/api/enhance` 告诉界面哪些阶段可用。

## 声音

一个声音可以由一段或多段素材组成。`POST /api/profiles` 带重复的 `capture`
字段即可创建；`GET /api/engines` 返回 `reference_limit_secs`，即拼接参考音频
被截断的长度，因为每个引擎只条件于这么长。

| 接口 | 含义 |
| --- | --- |
| `GET /api/profiles` | 已保存声音及时长、大小、素材段数 |
| `POST /api/profiles` | multipart `name`、`prompt_text`、`prompt`（WAV），或重复 `capture` id；可选 `reference_secs` |
| `POST/PUT /api/profiles/:id` | 编辑名称、文字稿、音频或 `reference_secs` |
| `POST /api/profiles/:id/captures` | JSON `{captures: [id, …]}` → 替换素材 |
| `GET /api/profiles/:id/audio` | 参考音频（`?engine=` 决定素材上限，`?max_secs=` 预览更短裁剪） |
| `DELETE /api/profiles/:id` | 删除声音（素材留在素材库） |
| `GET /api/profiles/:id/export` | 便携 `.lvvoice.zip`（清单 + WAV） |
| `POST /api/profiles/export` | JSON `{ids: [...]}` → 单个 `.lvvoices.zip` |
| `POST /api/profiles/import` | multipart `file`：单个或批量归档；`strategy=skip`（默认）/`copy`/`overwrite` |

声音可以带自己的 `reference_secs`（1–15 秒，且不超过引擎上限）。设置后会裁剪
交给引擎的音频，并用已安装的语音识别模型重新转写裁剪后的内容，保证保存的文字稿
仍然匹配；清除设置（`PUT /api/profiles/:id` 时传 `reference_secs=`）会回到完整
音频和原始文字稿。修改声音的素材或替换音频会清除该设置，因为裁剪后的文字稿不再
匹配。

## 历史

| 接口 | 含义 |
| --- | --- |
| `GET /api/history` | 生成的音频与转写，最新在前（`?task=asr` 筛选，`?q=` 搜索文本、来源名称与引擎） |
| `GET /api/history/:id/audio` | 生成的音频（`?format=mp3`，`?variant=original` 取效果前文件） |
| `GET /api/history/:id/input` | 变声记录保留的源音频 |
| `GET /api/history/:id/text` | 完整结果文本：转写或提示词 |
| `GET /api/history/:id/segments` | 转写时间轴 JSON |
| `GET /api/history/:id/subtitles?format=srt\|vtt` | 时间轴字幕文件 |
| `DELETE /api/history/:id` · `/api/history` | 删除单条或全部 |
| `POST /api/history/:id/effects` | JSON `{chain, preset?}` → 渲染 `processed.wav`；空效果链即回退 |
| `DELETE /api/history/:id/effects` | 删除处理后版本 |

历史最多保留 100 条或 1 GiB。应用效果时保留原始 `audio.wav`；处理后文件存在
旁边，并记录在条目上。

## 后期效果

`GET /api/effects` 一次返回效果目录与已保存预设：

```json
{
  "catalog": [
    {"kind": "gain", "label_key": "effects.gain", "params": [{"name": "gain_db", "min": -24, "max": 24, ...}]}
  ],
  "presets": [{"id": "…", "name": "Warm", "chain": {"effects": [...]}}]
}
```

支持的效果为 `trim`、`fade`、`normalize`、`gain`、`compressor`、`eq`、
`reverb` 与 `speed`；一条效果链最多 16 个效果，按顺序执行。取值范围：

| 效果 | 参数 |
| --- | --- |
| `trim` | `keep_seconds` 0–2 |
| `fade` | `fade_in`、`fade_out` 0–5 秒 |
| `normalize` | `peak_db` −24–0 |
| `gain` | `gain_db` −24–24 |
| `compressor` | `threshold_db` −60–0，`ratio` 1–20，`attack_ms` 0.1–100，`release_ms` 10–1000，`makeup_db` 0–24 |
| `eq` | `low_db`、`mid_db`、`high_db` −12–12 |
| `reverb` | `mix` 0–1，`decay_secs` 0.1–5，`pre_delay_ms` 0–100 |
| `speed` | `factor` 0.5–2 |

| 接口 | 含义 |
| --- | --- |
| `GET /api/effects` | 目录 + 预设 |
| `GET/POST /api/effects/presets` | 列出或创建命名预设 |
| `PUT/DELETE /api/effects/presets/:id` | 更新或删除预设 |
| `POST /api/effects/preview` | multipart `audio` + `chain` JSON → 渲染后的 WAV |

预设保存在 `data/effect-presets.json`；最多 100 条，名称唯一且不超过 80 字符。
声音可以把预设作为默认效果链；合成请求中显式的 `effects` 或 `effect_preset`
会覆盖它。

## 音频工具

`GET /api/tools` 返回 `{denoise, separation, mp3}`。`POST /api/tools/enhance`
不会直接返回音频，而是启动后台任务，因为人声分离大约需要两倍实时时间：

- multipart `audio`（WAV）+ `mode`（`denoise`、`vocals`、`instrumental`、
  `both`）→ `202 {"job_id": "…"}`
- 任务产物：`denoised.wav`、`vocals.wav`、`instrumental.wav`，`both` 还会
  额外生成 `stems.zip`
- 上传必须是 WAV，最大 200 MB、30 分钟
- 取消会终止分离进程并删除临时目录
- MP3 导出复用 `POST /api/audio/mp3`

## 字幕项目

一个**项目**把一条源音频与一组时间轴分段对应起来。

| 接口 | 含义 |
| --- | --- |
| `GET/POST /api/projects` | 列出，或用 multipart `audio`（WAV）或 `media`/`video`（任意 ffmpeg 格式）加可选 `name`、`subtitles`（SRT/VTT 文本）创建 |
| `GET/PATCH/DELETE /api/projects/:id` | 读取、更新（`{name?, source_language?, target_language?, segments?}`）或删除 |
| `GET /api/projects/:id/source` | 提取出的单声道 48 kHz WAV 音轨 |
| `GET /api/projects/:id/media` | 播放器使用的原始上传 |
| `POST /api/projects/:id/transcribe` | 对源音频识别，替换分段并写入历史 |
| `POST /api/projects/:id/synthesize` | 配音任务；重复 `segment` id 只重跑这些分段 |
| `GET /api/projects/:id/segments/:segment/audio` | 单段生成的音频 |
| `POST /api/projects/:id/mix` | 把配音混到源音频（`background_volume`、`voice_volume`、`ducking`） |
| `POST /api/projects/:id/export?format=video\|audio` | 封装视频或重跑混音 |
| `GET /api/projects/:id/export?format=srt\|vtt` · `/subtitles` | 字幕下载 |
| `GET /api/projects/:id/files/:name` | 已记录的导出（`mix.wav`、`export.mp4`） |

`POST /api/projects` 可以导入现成 SRT/VTT 文件；否则项目从空开始，由转写填充。
`PATCH` 会替换整个分段列表，所以编辑器每次发送所有行；时间必须有限、非负、
`end > start`，且起点位于片段内（允许重叠）。每段还带 `translated`、
`tts_path` 与 `status`；后两者由服务端维护，修改文字或译文会删除过期音频并
重置为 `pending`。

源文件可以是 WAV，也可以在安装 `ffmpeg`/`ffprobe` 后使用视频或压缩音频
（MP4、MOV、MKV、MP3、M4A 等）。非 WAV 上传会流式写盘而不是全部读入内存，
用 `ffprobe` 探测后提取第一条音轨为单声道 48 kHz WAV。`source.kind` 为
`video` 或 `audio`；视频项目还记录 `width`、`height` 与 `fps`。上传上限为
1 GB（WAV 为 200 MB，因为要在内存中解码）。`GET /api/health` 报告是否找到
`ffmpeg`；设置页可指定 `ffmpeg_path`，否则依次检查 `LAVEROCK_FFMPEG` 和
`PATH`。

配音使用项目保存的 `engine_id` 与 `voice_id`（通过 `PATCH` 设置；声音留空表示
引擎默认）。`POST /api/projects/:id/synthesize` 作为后台任务运行，译文非空时
朗读 `translated`，否则朗读 `text`，并为每段写一个 WAV。

`POST /api/projects/:id/mix` 按起点把配音铺到源音频上。源音频作为背景，音量由
`background_volume` 控制；开启 `ducking` 时，有配音处降到 35%，并用 100 ms
渐变过渡。结果是源采样率的单声道，并延伸到最后一个分段结束，即使超过源音频
长度。文件保存为 `mix.wav`，通过文件接口提供。

`POST /api/projects/:id/export?format=video` 封装视频项目：画面复制
（`-c:v copy`），音频使用已记录混音（`audio=mix`，默认，必须存在）或源音轨
（`audio=original`），分段作为软字幕（`subtitles=soft`，默认）或不带字幕
（`subtitles=none`）。软字幕在 MP4/MOV 中使用 `mov_text`，Matroska 中使用
SRT，WebM 中使用 WebVTT；无法容纳的容器会报错，除非关闭字幕。输出按项目时长
截断，保存为 `exports/export.<container>`，通过文件接口提供。

## 有声书

有声书是一棵章节/段落树，没有源音频，也没有时间轴。

| 接口 | 含义 |
| --- | --- |
| `GET/POST /api/audiobooks` | 列出，或用 JSON `{name, engine_id?, voice_id?}` 创建 |
| `POST /api/audiobooks/parse` | JSON `{text, title?, skip_front_matter?}` → `{title, chapters: [{title, segments: [string]}], segments}` |
| `POST /api/audiobooks/import` | multipart `file`（文本型 PDF）+ 可选 `skip_front_matter` → 与 parse 相同的结构 |
| `GET/PATCH/DELETE /api/audiobooks/:id` | 读取、更新或删除一本书 |
| `POST /api/audiobooks/:id/synthesize` | multipart；重复 `segment` 字段只重跑这些段落，`force=1` 重跑所有有文字的段落 → `202 {"job_id": …}` |
| `POST /api/audiobooks/:id/preview` | JSON 段落试听；返回 WAV，不写入书籍 |
| `POST /api/audiobooks/:id/export` | multipart `format=wav\|mp3\|mp3-split\|m4b`，可选 `bitrate`（16–128 kbps）→ `202` |
| `GET /api/audiobooks/:id/segments/:segment/audio` | 缓存的段落音频（MP3；旧书可能是 WAV） |
| `GET /api/audiobooks/:id/files/:name` | 已记录的导出文件 |

`/import` 接受最大 64 MB 的文本型 PDF。安装了 poppler 时使用 `pdftotext`，
否则回退到纯 Rust 提取器；扫描件没有文字层，会返回 400。

`PATCH` 接受 `name`、`engine_id`、`voice_id`、`params`、`effect_preset`、
`paragraph_gap_ms`（≤5000）、`chapter_gap_ms`（≤10000）与 `chapters`。段落
包含 `text`、`voice_id`、`trim`、`gain_db`、`pronunciations`、
`ignore_global_pronounce`，以及服务端维护的 `tts_path`、`tts_duration`、
`status`。修改文字、声音、裁剪、音量或替换表会使该段缓存失效；修改引擎、效果
预设或参数会使整本书失效。修改全局发音替换表会把所有书籍的段落标记为待生成。

不带显式 `segment` 列表的合成会跳过已完成段落，从上次停止处继续；每完成一段
立即保存，并在保存后发出一个 `segment` 任务事件（`{id, path, duration,
status}`），客户端可以在整本结束前播放该段。导出格式为 WAV、带 ID3 章节标记
的 MP3、按章节拆分的 ZIP，以及 M4B（需要 `ffmpeg`）。段落缓存是 128 kbps，
因此导出码率上限也是 128。

## 后台任务

长时间生成可以比启动它的请求活得更久。合成或变声请求带 `x-laverock-job: 1`
时，服务端立即返回 `202 {"job_id": "…"}`，工作在后台继续。任务存在于服务进程
中，产物保存在 `data/jobs/<id>/` 一天。

`GET /api/jobs/:id/events` 是 SSE 流：第一帧是 `snapshot`（`id`、`kind`、
`status`、`progress`、`message`、`artifacts`），随后回放缓冲事件并跟进实时
事件，直到 `done` 或 `error`。事件类型为 `stage`、`progress`、`audio`、
`artifact`、`segment`、`done`、`error`。重连会回放错过的事件。`POST …/cancel` 设置取消
标志；工作进程会在分段之间停止。

## 系统、模型与设置

`GET /api/engines` 还会报告每个引擎的运行状态：`loaded`、`resident`（是否
保留子进程）、该进程的 `pid`，以及 `backend`（`onnx`、`audiocpp`、
`llama.cpp` 或 `python`）。`GET /api/system` 汇总相同数据并附带内存（RSS）。
`POST /api/engines/:id/unload` 释放内存但不会从磁盘删除。

`GET /api/update` 读取配置通道的发布清单，返回
`{current, latest, available, channel, url, notes, published_at}`。没有稳定
清单时返回 `latest: null` 和 `reason: "no_stable_release"`。

`GET /api/models`、`POST /api/models/:id/install` 与 `POST /api/models/reload`
仅在桌面端可用。`GET/POST /api/settings` 读写下载代理、镜像、工作区、ffmpeg
路径、界面语言与更新通道。`GET/POST /api/settings/lan` 开关局域网监听。

引擎参数由各引擎清单声明，服务端用与界面相同的列表校验；`GET /api/engines`
会返回这些参数。每个引擎还带本地化 `description`（`{"en": …, "zh": …}` 或
纯字符串）供模型选择器显示。

## 示例

```sh
curl -X POST http://127.0.0.1:8787/api/engines/sherpa-onnx-zipvoice-distill-int8-zh-en-emilia/synthesize \
  -F text='你好，这是一段测试。' \
  -F prompt=@reference.wav \
  -F prompt_text='参考音频里说的话' \
  -o out.wav
```

复用已保存声音，不必每次上传参考音频：

```sh
curl http://127.0.0.1:8787/api/profiles                       # 查找 id
curl -X POST http://127.0.0.1:8787/api/engines/voxcpm2/synthesize \
  -F text='Hello from a saved voice.' \
  -F profile_id=p1793075127-c66c \
  -o out.wav
```

## OpenAI 兼容 API

为 OpenAI TTS API 编写的客户端——官方 SDK、Open WebUI、Home Assistant、
SillyTavern、脚本——只需修改 base URL 即可使用。没有 API Key；
`Authorization` 会被接受并忽略。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/v1/models` | 已安装引擎及 `tts-1` 别名 |
| GET | `/v1/models/{id}` | 单个模型条目 |
| POST | `/v1/audio/speech` | JSON 请求 → 音频 |

`model` 是已安装引擎 id，或 `tts-1` / `tts-1-hd` / `gpt-4o-mini-tts`（使用
所请求声音的引擎）。`voice` 对预置音色引擎是预置 id（`af_heart`、
`zm_xiaoni` 等），对克隆引擎是已保存声音的名称或 id。`response_format` 为
`wav`（默认）、`mp3` 或 `pcm`（无头 16 位小端单声道）。错误使用 OpenAI 的
`{"error": {"message", "type", "param", "code"}}` 结构。

```sh
curl http://127.0.0.1:8787/v1/audio/speech \
  -H 'Content-Type: application/json' \
  -d '{"model":"tts-1","input":"Hello world.","voice":"af_heart","response_format":"mp3"}' \
  -o speech.mp3
```

官方 Python SDK：

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key="unused")
resp = client.audio.speech.create(
    model="tts-1", voice="zm_xiaoni", input="你好，世界。"
)
resp.write_to_file("speech.mp3")
```
