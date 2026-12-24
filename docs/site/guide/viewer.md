# 浏览器查看器 <StatusTag status="preview" />

本页说明如何打开 CodeGraph 的浏览器查看器，以及每个视图的用途。

查看器读取项目已有的索引，在你本机的浏览器中展示：一个符号的调用方、源码和被调用方并排显示，一个文件的大纲，一个函数到另一个函数的调用路径，按模块划分的仓库结构图，类型的继承层级，没有任何代码到达的符号，应用的各个页面，以及从一个页面、一个接口或一个函数出发会发生什么。它目前是**预览**功能：默认关闭，需要手动开启，各视图今后仍可能调整。查看器界面只有英文。

## 打开查看器

```sh
CODEGRAPH_UI=1 codegraph ui                # 当前所在的已建立索引的项目
CODEGRAPH_UI=1 codegraph ui ~/code/my-app  # 另一个已建立索引的项目
CODEGRAPH_UI=1 codegraph ui --no-open      # 只打印地址，不打开浏览器
CODEGRAPH_UI=1 codegraph ui --read-only    # 同时拒绝保存 Trail
```

未设置 `CODEGRAPH_UI=1` 时，这个命令会被拒绝，也不会出现在 `--help` 中。查看器默认监听 `127.0.0.1`（`--host` 可以改用其他地址），使用 4747 端口或其后第一个空闲端口（`--port` 可以指定），按 `Ctrl+C` 停止。要在令牌保护下把它提供给其他机器，请参阅 [Serving to other machines](../../ui.md#serving-to-other-machines)。

它从不建立或修改索引：请先用 `codegraph init` 为项目建立索引。它唯一会写入的内容是你主动保存的 **Trail**（在代码中的一段浏览路径），保存在 `.codegraph/ui/trails/` 下。

在任何页面按 `Ctrl+K`（macOS 上是 `⌘K`）都可以搜索符号或文件，也可以直接询问路径，例如 `how does checkout reach tax`。

## Start（首页）

<ScreenFigure src="/screens/viewer-home-light.webp" dark="/screens/viewer-home-dark.webp" width="1440" height="900" alt="本仓库在查看器中的首页：项目名称与索引状态、三个入口，以及索引构成、已保存的 Trail、被依赖最多的符号、代码从哪里开始运行、测试覆盖范围和按语言统计的文件。" />

查看器打开时显示首页，内容全部来自已有的索引。项目名称和索引状态下方有三个入口：**Open the map**（打开结构图）、**Search**（搜索）和 **Read a flow**（阅读调用路径）。下方的卡片依次列出：

- 图中包含的内容，按节点类型和边类型统计；
- 你保存的 Trail；
- 被最多代码依赖的生产代码符号；
- 代码从哪里开始运行：在顶层执行代码的文件；索引中有路由时，列出路由；
- 能到达最多其他文件的测试文件；
- 按语言统计的已索引文件。

点击任何名称都会打开对应的符号或文件；**All entry points**（全部入口）按文件分组列出所有入口。

## Symbol（符号）

<ScreenFigure src="/screens/viewer-symbol-light.webp" dark="/screens/viewer-symbol-dark.webp" width="1440" height="900" alt="方法 IndexPaths::resolve 的 Symbol 视图：左侧是调用方，中间是标出每处调用的源码，右侧是它调用的函数。" />

中间一栏是符号的源码，它发出的每个调用都在页边标出，并连到右侧一栏，右侧列出它调用的内容。左侧一栏按文件分组列出调用方，下方的 **Blast radius**（影响范围）统计改动会波及的范围：直接调用方、三层以内的调用方，以及其中的生产代码文件和测试文件。点击任何名称都会打开对应的符号，顶部的 Trail 栏记录你走过的路径。

<ScreenFigure src="/screens/viewer-symbol-when-light.webp" dark="/screens/viewer-symbol-when-dark.webp" width="1440" height="900" alt="Angular RealWorld 应用中 FollowButtonComponent::toggleFollowing 的 Symbol 视图：中间是源码，右侧是它跳转到 /login 的导航以及对 follow 和 unfollow 的调用，每一项都标有执行条件。" caption="代码来自 Angular RealWorld 示例应用（gothinkster/angular-realworld-example-app，MIT 许可证）。" />

只在某个条件下执行的调用，会在右侧一栏标出这个条件：图中跳转到 `/login` 的导航在用户未登录时执行，`follow` 在 `isAuthenticated && !this.profile.following` 时执行，`unfollow` 在另一个分支中执行。条件是从 TypeScript、JavaScript、Swift、Python、Java、Kotlin、C#、Go、C、C++ 和 Objective-C 文件的当前源码中读取的。

## Type hierarchy（类型层级）

<ScreenFigure src="/screens/viewer-hierarchy-light.webp" dark="/screens/viewer-hierarchy-dark.webp" width="1440" height="900" alt="trait FrameworkResolver 的 Symbol 视图，类型层级中列出实现它的八个类型。" />

对于类、接口或 trait，Symbol 视图会增加它的层级：上方是它继承和实现的类型，下方是继承或实现它的类型。经由这类类型分发到多个实现的调用会被标出，因为它没有唯一的静态目标。

## File（文件）

<ScreenFigure src="/screens/viewer-file-light.webp" dark="/screens/viewer-file-dark.webp" width="1440" height="900" alt="index_paths.rs 的 File 视图：左侧是导入它的文件，中间是带有引入和引出数量的大纲，右侧是它自己的导入。" />

文件大纲按源码顺序列出其中的符号，以及每个符号被引用和引用外部的数量。两侧分别是导入它的文件和它导入的文件；索引之外的名称（例如标准库路径）会列出，但没有链接。**Whole-file source**（整个文件）按行显示文件内容及其中的调用。

## Flow（调用路径）

<ScreenFigure src="/screens/viewer-flow-light.webp" dark="/screens/viewer-flow-dark.webp" width="1440" height="900" alt="从 cmd_explore 到 explore_file_header 的 Flow 视图：五张卡片，每张对应一次调用，并在发出下一次调用的那一行打开；下方的表格列出每一步及其置信度。" />

Flow 回答「A 是怎样调用到 B 的」：每张卡片是一步，在发出下一次调用的那一行打开，下方的表格列出每一步的调用位置和匹配置信度。这张截图展示的是 CodeGraph 自身的 `codegraph explore` 命令调用到同时为 MCP 工具服务的引擎。如果两者之间没有调用链，视图会如实说明，并列出常见原因，例如回调或反射调用。

<ScreenFigure src="/screens/viewer-flow-when-light.webp" dark="/screens/viewer-flow-when-dark.webp" width="1440" height="900" alt="Angular RealWorld 应用中从 toggleFollowing 到 follow 的 Flow 视图：两张卡片，连线上标有这次调用的执行条件，下方表格的 Runs when 一栏也列出同一个条件。" caption="代码来自 Angular RealWorld 示例应用（gothinkster/angular-realworld-example-app，MIT 许可证）。" />

只在某个条件下执行的一步，会在连线上和表格的 **Runs when** 一栏标出这个条件。

## Map（结构图）

<ScreenFigure src="/screens/viewer-map-light.webp" dark="/screens/viewer-map-dark.webp" width="1440" height="900" alt="crates 目录的结构图：每个 crate 是一个方框，标有符号数和文件数，按依赖关系分层，每个 crate 位于它所依赖的 crate 之上。" />

结构图把文件归入模块，并按依赖关系排列：每个模块位于它所依赖的模块之上一层，因此基础模块在最下方，入口在最上方。连线的粗细表示两个模块之间的调用、导入和类型引用的数量。可以在右侧选择目录和分组深度；**Copy image** 和 **Download SVG** 按当前显示导出结构图。

## Dead code（未被到达的代码）

<ScreenFigure src="/screens/viewer-dead-light.webp" dark="/screens/viewer-dead-dark.webp" width="1440" height="900" alt="Dead code 视图：列出索引中没有任何代码到达的符号；右侧说明有多少没有被引用的符号未列入清单，以及原因。" />

Dead code 列出索引中没有任何代码到达的符号，按大小排列。右侧面板说明清单排除了哪些符号以及原因，例如导出的符号、测试文件中的符号、组件文件中可能被模板引用的符号等。剩下的符号没有静态引用，但这并不能证明它们没有被使用：宏、trait 对象和反射仍可能到达它们。

## Start、Entry points、Screens 和 Steps

Start 页面概括整个索引：索引包含的内容、被依赖最多的符号、执行的起点，以及覆盖范围最广的测试。**Entry points** 完整列出这些起点，已保存的 Trail 排在最前。

<ScreenFigure src="/screens/viewer-screens-light.webp" dark="/screens/viewer-screens-dark.webp" width="1440" height="900" alt="Angular RealWorld 应用的 Screens 视图：入口页面下方按行排列的十个页面，上方虚线框中是从多个页面发起跳转的组件，右侧列出连接最多的页面。" caption="代码来自 Angular RealWorld 示例应用（gothinkster/angular-realworld-example-app，MIT 许可证）。" />

**Screens** 按用户看到的样子画出应用：每个页面一个方框，从一个页面到另一个页面的每种方式一条连线，连线上标出它发生的条件。选中一个页面会高亮它的连线。它需要客户端路由，例如 React Router、Next.js、SvelteKit、Vue Router、Angular Router 或 Expo Router；其他项目会显示没有找到页面跳转。

<ScreenFigure src="/screens/viewer-steps-light.webp" dark="/screens/viewer-steps-dark.webp" width="1440" height="900" alt="Angular RealWorld 应用中从 /login 页面出发的 Steps 视图：表单的 ngSubmit 触发的处理函数 submitForm，它可能发出的两个请求，以及它通往的页面。" caption="代码来自 Angular RealWorld 示例应用（gothinkster/angular-realworld-example-app，MIT 许可证）。" />

**Steps** 画出从一个页面、一个接口或一个函数出发会发生什么：触发的处理函数及其触发方式，进入原生代码或发往服务器的调用，对 store 的写入，以及离开代码的调用（例如一次请求、一次数据库写入或一个响应），每一步都标出它的执行条件。普通函数之间的调用合并在步骤之间的连线里。

<ScreenFigure src="/screens/viewer-steps-order-light.webp" dark="/screens/viewer-steps-order-dark.webp" width="1440" height="900" alt="按代码顺序阅读 submitForm 的 Steps 视图：第一条连线上的提前退出检查，对 this.authType === 'login' 的判断及其 yes、no 两个分支，各自发出一个请求，两个分支最后都到达首页。" caption="代码来自 Angular RealWorld 示例应用（gothinkster/angular-realworld-example-app，MIT 许可证）。" />

**In order**（按顺序）按代码的执行顺序阅读一个处理函数或接口：一条连线表示「然后」，判断框只写一次条件，从它出发的每条连线给出一个答案。[查看器参考](../../ui.md#api)说明了这两个视图读取的内容。

## 主题

查看器跟随系统的浅色或深色设置，也可以用左侧栏底部的主题控件手动选择。窗口宽度小于 600 px 时，底部标签栏取代左侧栏，Symbol 视图一次只显示一个窗格。

## 安全边界

查看器只监听 `127.0.0.1`。`Host` 或 `Origin` 不属于它自己的请求，以及缺少专用请求头的写入请求，都会被拒绝。它只打开索引中记录的、位于项目内的文件。[查看器参考](../../ui.md#boundary)列出了全部检查。
