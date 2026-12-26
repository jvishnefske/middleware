# Model-Based Engineering Platform: Capability Specification

| | |
|---|---|
| **Document type** | Functional capability specification (clean-room input) |
| **Reference scope** | MATLAB® and Simulink® product families, release R2026b |
| **Basis** | Public MathWorks product pages, documentation landing pages, and two introductory-course outlines, reviewed 2026-11-30 |
| **Status** | Draft v0.2, for team review |
| **Review** | Product-team redlines RL-001 to RL-019; dispositions in the companion use-case spec §9 |

---

## 0. How to read this document

### 0.1 Purpose

This document lists **what** a numerical-computing and model-based engineering platform has to do and **why** users need each capability. It uses the MATLAB and Simulink product families as the yardstick for scope. It says nothing about **how** any capability is, or should be, implemented. Internal algorithms, the reference product's file-format internals, and architecture are out of scope. (The new product's own model format is a requirement, ED-12.)

### 0.2 Clean-room provenance rules applied

- **Inputs:** only publicly reachable product pages, documentation category/landing pages, and the module and lesson titles of two introductory courses. Every input is listed in §10. No source code, binaries, file-format internals, licensed software sessions, or course exercise content were examined.
- **Wording:** everything here is written fresh. No documentation text is reproduced. Generic engineering terms (for example "integrator", "saturation", "lookup table", "MC/DC") are used because they are the field's vocabulary, not product-specific expression.
- **Names:** MathWorks product names appear only as *traceability labels* so reviewers can confirm coverage. They are trademarks of The MathWorks, Inc. and should not be used as names, identifiers, or branding in the new product.
- **Audit:** each section cites the sources it was derived from (§10) so the clean-room record can be reconstructed.

### 0.3 Conventions

- **Capability IDs** take the form `AREA-NN` (for example `LANG-04`). IDs are stable: add new ones at the end of a list and don't renumber.
- **Priority** is a *suggestion for discussion*, not a finding from the sources:
  - **P0, Baseline:** what a first-day user expects. Parity with the introductory courses in §4.1 and §5.1.1.
  - **P1, Core:** needed for routine professional use.
  - **P2, Lifecycle:** needed for production embedded development and high-integrity (safety-critical) work.
  - **P3, Ecosystem:** domain-specific extensions, good candidates for plugins or partners.
- **"Reference"** in a table points to the reference product that provides the capability, for traceability only.

### 0.4 Product scope for v1 (RL-018)

This document is a **catalog** of what the reference product family does. The v1 product, the first release of the new tool, deliberately implements a small, complete slice of it: **the mobile-robot use case end to end**, at the reference-simulation, SIL, and HIL tiers. That use case is defined in the companion document `robot-simulation-use-case.md`.

| In v1 scope | Non-goals for v1 (until re-prioritized) |
|---|---|
| Every capability the companion's §3 workflow cites, including ED-12 (canonical model format), SIG-09 (identifier contract), ARCH-08, ED-11, SIM-01 (fixed-step), SIM-04, SIM-06, SIM-09, DD-01 | **Part A** (a general numerical-computing environment). The metrics, plots, and exports the acceptance tests need are built into the tool instead. |
| CG-16 (WASM payload generation for the middleware target) | **§5.1–§5.5** (state machines, discrete-event simulation, physical modeling, systems engineering, control design) |
| The companion's TGT, HIL, and SAFE requirements (§7 there) | **§5.6 except CG-16**: C/C++, GPU, HDL, and PLC generation (CG-01/02 and the rest stay P2) |
| NFR-01, NFR-06, NFR-07, NFR-08, NFR-11, NFR-18, and any other NFR these pull in | **Part D** (the domain ecosystem); variable-step solvers (SIM-15, P2) |

Anything not reachable from the left column is a non-goal for v1. §8's phasing remains the long-term suggestion for the full catalog.

---

## 1. Problem statement and product vision

Engineers and scientists repeatedly need to:

1. **Explore data and develop algorithms quickly,** in notation close to the mathematics they already know.
2. **Predict how a combined system of software and physics will behave** before hardware exists, or when testing on hardware is dangerous, slow, or expensive.
3. **Turn a validated design into deployable software or hardware** without a manual, error-prone re-implementation step.
4. **Prove to themselves, their customers, and regulators** that the delivered system meets its requirements.

The reference platform addresses these with two tightly coupled environments:

- A **numerical computing environment**: an interactive, array-oriented language with integrated mathematics, data handling, plotting, app building, and software-engineering tooling (Part A, §3).
- A **graphical system-modeling and simulation environment**: systems are described as hierarchical block diagrams, simulated over time, verified, and transformed into production code (Parts B and C, §4–§5).

Together they enable **Model-Based Design**, where an executable model is the central artifact from requirements through architecture, design, implementation (generated code), and test. Traceability links connect all of these, a chain the vendor calls a "digital thread".

**Why this matters to customers:**

- Defects are found earlier, in simulation, where they are cheap to fix.
- Generated code removes the hand-translation step and the bugs it introduces.
- The same model and test cases are reused at each verification stage: model, software-in-the-loop (SIL), processor-in-the-loop (PIL), and hardware-in-the-loop (HIL).
- Regulated industries (automotive, aerospace, rail, medical, industrial) get evidence for certification as a by-product of normal work.

The reference vendor's public material cites outcomes such as roughly twice-as-fast iteration compared with document-driven development, and large reductions in physical testing. The vendor positions the product family around safe, deterministic systems and continuous verification.

---

## 2. Personas

| Persona | Primary goals | Key capability areas |
|---|---|---|
| **Student / new user** | Learn numerical computing and dynamic-system modeling with minimal setup | §3.1–3.6, §4.1–4.4, browser access (ENV-10) |
| **Data analyst / scientist** | Import, clean, analyze, and visualize data; share results | §3.2, §3.5, §3.6, §3.3 (live notebooks) |
| **Algorithm developer** | Prototype and refine algorithms; hand off for deployment | §3.1–3.4, §3.8, §3.11, code generation (§5.6) |
| **Controls engineer** | Model plant and controller, tune, validate closed-loop behavior | §4.5–4.9, §5.1, §5.3, §5.5 |
| **Systems engineer / architect** | Capture requirements and architecture, allocate, run trade studies | §5.4 |
| **Embedded software engineer** | Generate efficient, standards-compliant production code and integrate it | §5.6, §4.6 (scheduling), §4.8 (data) |
| **Verification / test engineer** | Author requirements-based tests, measure coverage, run SIL/PIL/HIL in CI | §5.7, §5.8 |
| **Safety / certification lead** | Produce compliance evidence; qualify tools | §5.7, §5.10, NFR-06/07 |
| **Hardware / FPGA engineer** | Generate and verify HDL from validated models | §5.6 (CG-10) |
| **Lab / HIL engineer** | Run models in real time against real hardware | §5.8 |
| **Tool / platform administrator** | Deploy, license, standardize, and automate the toolchain across teams | §3.10, §3.11, NFR-11/16 |
| **Educator** | Build courses, auto-grade assignments | §6 (teaching family) |

---

## 3. Part A: Numerical computing environment (MATLAB-equivalent)

*Sources: S1–S13, S41, S44.*

### 3.1 Language fundamentals

**Purpose:** a language whose basic unit is the whole matrix or array rather than a single number, so engineers can write computations the way they appear on paper.

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| LANG-01 | **Array-first semantics.** Every value is an array (a scalar is 1×1). Operations apply to entire arrays without explicit loops. | Matches mathematical notation, shortens code, and lets the runtime use optimized numeric libraries. | P0 |
| LANG-02 | **Interactive command evaluation.** A prompt evaluates statements immediately, keeps a persistent workspace of named variables, and displays results unless suppressed. | Enables exploration, quick checks, and incremental algorithm development. | P0 |
| LANG-03 | **Array construction and manipulation:** literal construction, ranges, concatenation, reshaping, permuting, repeating, sorting, flipping, and size/shape queries. | These are the most common building blocks of data-handling code. | P0 |
| LANG-04 | **Rich indexing:** positional, range, end-relative, logical (mask), and linear indexing. Arrays can grow or shrink by assignment and deletion. | Selecting and updating subsets of data is the most frequent operation in analysis code. | P0 |
| LANG-05 | **Operators:** arithmetic with distinct *matrix* and *element-wise* forms, relational, logical (element-wise and short-circuit), set operations, and rounding/remainder. | Users need both linear-algebra notation and element-wise data processing, without ambiguity between them. | P0 |
| LANG-06 | **Automatic size-compatible expansion** of operands in element-wise operations (for example a row combined with a column). | Removes boilerplate replication code and a common source of errors. | P1 |
| LANG-07 | **Control flow:** conditional branching, multi-way selection, counted and conditional loops, early exit and continue, and exception blocks. | General-purpose programming completeness. | P0 |
| LANG-08 | **Dynamic typing with numeric default:** variables are created by assignment, and numbers default to double precision. | Low ceremony for exploratory work, and numerically safe defaults for engineering math. | P0 |

### 3.2 Data types

**Purpose:** first-class containers for the kinds of data engineers actually handle: numbers, text, time, categories, heterogeneous tables, and nested records.

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| DT-01 | **Numeric types:** double (default), single, signed and unsigned integers from 8 to 64 bits, and complex values. | Covers both scientific precision needs and memory- or hardware-constrained work. | P0 |
| DT-02 | **Text:** character arrays and a separate string-array type, with search, replace, split, join, pattern matching, and formatting. | Labels, file names, parsing, and reporting all depend on text. | P0 |
| DT-03 | **Dates and times:** absolute date-times (time-zone aware), durations, and calendar durations, with arithmetic and flexible display formats. | Time-stamped measurement data is ubiquitous, and calendar math is error-prone without native support. | P1 |
| DT-04 | **Categorical arrays:** values drawn from a finite set of labels, optionally ordered. | Memory-efficient, self-documenting qualitative data that supports grouping and statistics. | P1 |
| DT-05 | **Tables:** column-oriented tabular data where each named column can have a different type, with row names and metadata. | The dominant shape of real-world data (CSV, spreadsheets, databases). | P0 |
| DT-06 | **Timetables:** tables indexed by time, with resampling, synchronization, and time-window selection. | Sensor logs and test data are time-indexed and must be aligned across sources. | P1 |
| DT-07 | **Structures:** records with named fields of any type and size, which can be nested and arrayed. | Group related heterogeneous data such as configurations and results. | P0 |
| DT-08 | **Cell arrays:** containers whose elements can hold any type and size. | Hold ragged or mixed collections. | P0 |
| DT-09 | **Function handles and anonymous functions:** functions as values. | Needed to pass functions to solvers, optimizers, callbacks, and higher-order operations. | P0 |
| DT-10 | **Dictionaries:** key-to-value maps with typed keys and values. | Fast lookup by identifier, a staple of general programming. | P1 |
| DT-11 | **Time-series objects:** sampled data vectors with associated time and metadata. | Legacy and simulation-oriented time-data workflows. | P2 |
| DT-12 | **Type identification and conversion** between all of the above (numeric↔text, table↔struct↔cell, and so on). | Data moves between representations constantly. | P0 |
| DT-13 | **Fixed-point numeric types** with configurable word length, scaling, overflow, and rounding behavior. Reference: Fixed-Point Designer (add-on). | Embedded processors and FPGAs often lack floating point. Designers must simulate exact target arithmetic before deployment. | P2 |

### 3.3 Programming

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| PROG-01 | **Scripts:** files of commands run as if typed at the prompt, sharing the caller's workspace. | Lowest-friction automation for repeatable work. | P0 |
| PROG-02 | **Functions:** isolated workspaces, multiple inputs and outputs, optional and variable-length arguments, argument validation, and local and nested helper functions. | Reusable, testable units of logic. | P0 |
| PROG-03 | **Live (literate) scripts and functions:** a single document combining code, formatted text, equations, images, hyperlinks, inline outputs and plots, and interactive controls, exportable to common document formats. | Reproducible analysis that explains itself, used for teaching, reports, and sharing results. | P1 |
| PROG-04 | **Object-oriented programming:** classes with properties, methods, events and listeners, inheritance, access control, value vs. reference semantics, and enumerations. | Structuring large applications and defining domain-specific data types. | P1 |
| PROG-05 | **Files, folders, and search path:** a path-based mechanism decides which function a name refers to, plus file-system operations. | Organizing code across projects and resolving name conflicts predictably. | P0 |
| PROG-06 | **Background and scheduled execution:** run work asynchronously or at a specified time without blocking the interactive session. | Keeps the environment responsive during long tasks, and supports periodic jobs. | P1 |
| PROG-07 | **Code and secret protection:** distribute code in a form that hides source, and handle sensitive values (credentials) safely. | Protects intellectual property when sharing tools with customers or suppliers. | P1 |
| PROG-08 | **Exceptions and dynamic evaluation:** structured errors with identifiers, messages, and call stacks; catch and rethrow; evaluate expressions built at run time. | Robust error handling and meta-programming. | P1 |

### 3.4 Mathematics

**Purpose:** a broad, numerically robust standard library, with core linear algebra backed by processor-optimized routines.

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| MATH-01 | **Elementary math:** trigonometric, exponential/logarithmic, complex, rounding, remainder, and discrete math (primes, factorials, GCD/LCM). | Foundation for all other computation. | P0 |
| MATH-02 | **Linear algebra:** solving linear systems, factorizations, eigenvalues, singular values, matrix functions, and structure tests (symmetric, triangular, and so on). | Core of engineering analysis, control, signal processing, and statistics. | P0 |
| MATH-03 | **Random numbers:** multiple generator algorithms, explicit seeds, and independent streams. | Reproducible Monte Carlo studies and statistically valid parallel simulation. | P1 |
| MATH-04 | **Interpolation:** 1-D to N-D gridded and scattered-data interpolation, gridding, and piecewise polynomials/splines. | Resampling measurements, building lookup tables, and smoothing. | P1 |
| MATH-05 | **Basic optimization:** minimization of scalar and multivariable functions, nonnegative least squares, and root finding for nonlinear equations. | Parameter fitting and design sizing without add-ons. | P1 |
| MATH-06 | **Integration and differential equations:** numerical quadrature (1-D to 3-D), ODE solvers for stiff and non-stiff problems, event detection, and delay, boundary-value, and simple partial differential equations. | Simulating dynamic systems directly in code. | P1 |
| MATH-07 | **Fourier analysis and filtering:** FFT/inverse FFT in N dimensions, convolution, and basic digital filtering. | Spectral analysis and signal conditioning. | P1 |
| MATH-08 | **Sparse matrices:** storage, arithmetic, reordering, and iterative solvers. | Large finite-element, network, and optimization problems that would not fit in memory as dense matrices. | P1 |
| MATH-09 | **Graphs and networks:** directed and undirected graphs with shortest paths, connectivity, centrality, and plotting. | Dependency analysis, routing, and network science. | P1 |
| MATH-10 | **Computational geometry:** triangulation, convex hulls, bounding regions, Voronoi diagrams, and polygon operations. | Meshing, spatial analysis, and geometry processing. | P1 |
| MATH-11 | **Quantum computing:** construction and simulation of gate-based quantum circuits, and quadratic unconstrained binary optimization (QUBO) problems. | An emerging area that the reference vendor now includes in the base product. | P3 |

### 3.5 Data import, analysis, and big data

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| DATA-01 | **Import/export** of delimited text, spreadsheets, the platform's native binary data file, images, audio, video, and common scientific formats, with interactive import tools that generate equivalent code. | Data arrives in many formats, and generated import code makes the process repeatable. | P0 |
| DATA-02 | **Web access:** HTTP requests, JSON encoding and decoding, and reading data from URLs. | Pull data from services and APIs. | P1 |
| DATA-03 | **Large and out-of-memory data:** chunked readers over file collections ("datastores"), arrays too large for memory that defer evaluation ("tall arrays"), map-reduce style processing, partial read/write of variables inside native data files, columnar (Parquet) I/O, and memory-mapped files. | Real data sets often exceed RAM or are spread across thousands of files. | P1 |
| DATA-04 | **Preprocessing:** missing-data handling, outlier detection, normalization, smoothing, detrending, grouping, and aggregation. | Most analysis time goes into cleaning data. | P1 |
| DATA-05 | **Descriptive statistics and basic regression.** | Summarize and model data without add-ons. | P1 |
| DATA-06 | **Interactive exploration:** visual exploration tools, plus *sonification* (rendering data as sound). | Insight without writing code, and accessibility for low-vision users. | P1 |
| DATA-07 | **Experiment management:** define a set of runs over parameter values, execute them, and compare the results side by side. | Systematic studies instead of ad-hoc reruns. | P2 |

### 3.6 Graphics and visualization

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| GFX-01 | **2-D plots:** line, scatter, bar, histogram, area, stairs, stem, error bars, polar, and more. | Visualizing results is how engineers check work and communicate. | P0 |
| GFX-02 | **3-D and volume plots:** surface, mesh, contour, quiver, slice, and isosurface. | Fields, response surfaces, and spatial data. | P1 |
| GFX-03 | **Labels, annotations, legends, multiple and dual y-axes, and tiled multi-plot layouts.** | Publication-quality, self-explanatory figures. | P0 |
| GFX-04 | **Interactivity:** zoom, pan, rotate, data tips, and brushing/linking of selected points. | Inspecting data directly in the figure. | P1 |
| GFX-05 | **Styling and themes,** including light and dark appearance. | Consistent corporate styling and user comfort. | P1 |
| GFX-06 | **Images:** read, write, display, and modify raster images. | Image data is common in test and measurement. | P1 |
| GFX-07 | **Animation:** update graphics over time and record them. | Communicating dynamic behavior. | P2 |
| GFX-08 | **Export and print** to raster and vector formats. | Reports, papers, and presentations. | P0 |
| GFX-09 | **Graphics object model:** every visual element is an object with properties that can be queried and set programmatically. | Fine-grained customization and building visual apps. | P1 |
| GFX-10 | **Performance for large data sets.** | Plots must remain responsive with millions of points. | P1 |

### 3.7 App building

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| APP-01 | **Visual app designer:** drag-and-drop layout combined with an integrated code editor for behavior. | Lets non-specialists build GUIs for their algorithms. | P1 |
| APP-02 | **Programmatic UI construction** using the same component set. | Dynamic or generated interfaces, and version-control-friendly UI code. | P1 |
| APP-03 | **Component catalog:** buttons, sliders, edit fields, tables, trees, tabs, gauges, lamps, embedded plots, and HTML containers. | Covers common engineering-tool UIs without custom work. | P1 |
| APP-04 | **Embeddable notebook tasks:** small UIs embedded in live scripts that generate code as the user adjusts parameters. | Guides users through common operations while keeping a reproducible code record. | P2 |
| APP-05 | **Custom reusable UI components** that can be added to the catalog. | Domain-specific widgets shared across teams. | P2 |
| APP-06 | **Packaging and sharing:** distribute an app to other users of the environment, or package it as a standalone desktop or web app (see DEP-01/04). | Gets tools into the hands of people who don't use the environment. | P1 |
| APP-07 | **Automated app testing:** script user gestures (press, drag, type) against an app in tests. | Regression-test GUIs in CI. | P2 |

### 3.8 Software development tooling

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| DEV-01 | **Code editor with live analysis:** syntax highlighting, inline warnings, suggested fixes, and refactoring. | Catches defects while typing. | P0 |
| DEV-02 | **Debugger:** line, conditional, and on-error breakpoints; stepping; call-stack navigation; workspace inspection. | Essential for diagnosing logic errors. | P0 |
| DEV-03 | **Profiling and memory analysis.** | Finding performance bottlenecks and memory waste. | P1 |
| DEV-04 | **Projects:** define a project's files, path, and startup/shutdown actions; analyze dependencies and find required files; share as a unit. | Reproducible environments for teams and large codebases. | P1 |
| DEV-05 | **Source control integration** (Git, Subversion), including comparing and merging non-text artifacts such as models and data files. | Team development on modern workflows. | P1 |
| DEV-06 | **Package management:** create packages with dependency metadata; install and resolve dependencies. | Sharing and reusing libraries at scale. | P1 |
| DEV-07 | **Documentation integration:** custom package documentation appears in the built-in help system. | Discoverability of internal libraries. | P2 |
| DEV-08 | **Testing framework:** script-, function-, and class-based unit tests, fixtures, parameterization, mocks, performance tests, and code coverage. | Quality assurance and regression protection. | P1 |
| DEV-09 | **Build automation:** declarative build tasks (code checks, tests, packaging) with dependency and incremental logic. | Consistent builds locally and in CI. | P1 |
| DEV-10 | **Continuous integration** with common on-premises and cloud CI services. | Automated verification on every change. | P1 |

### 3.9 External language interfaces

**Purpose:** two-way integration, so the environment can reuse existing code and be embedded inside other systems.

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| EXT-01 | **C and C++:** call native libraries directly, build native extension functions, and embed the computation engine in C/C++ programs. | Reuse of legacy and performance-critical code. | P1 |
| EXT-02 | **Python:** call Python libraries from the environment, and call the environment from Python. | Python is the dominant adjacent ecosystem, especially for AI. | P1 |
| EXT-03 | **Java:** both directions. | Enterprise integration. | P2 |
| EXT-04 | **.NET:** both directions. | Windows enterprise integration. | P2 |
| EXT-05 | **COM** (Windows component automation). | Office and legacy Windows automation. | P3 |
| EXT-06 | **Fortran:** write subroutines callable from the environment. | Legacy scientific code. | P3 |
| EXT-07 | **Web services:** REST/HTTP client, and expose functions as web services (see DEP-03). | Service-oriented integration. | P1 |

### 3.10 Environment and platform

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| ENV-01 | **Desktop IDE:** command prompt, editor, variable browser, file browser, plot windows, and configurable layout and appearance (fonts, colors, shortcuts). | Integrated, low-friction workflow. | P0 |
| ENV-02 | **Startup options:** command-line flags, startup and shutdown scripts, and a non-interactive (batch, no-GUI) mode. | Automation, servers, and CI. | P1 |
| ENV-03 | **Add-on manager:** discover, install, update, and remove add-ons, optional features, apps, packages, and hardware support. | Extensible platform with managed dependencies. | P1 |
| ENV-04 | **Platform and license queries:** report computer, OS, installed products, and versions. | Environment-aware code and support diagnostics. | P1 |
| ENV-05 | **System commands:** invoke OS commands and read/set environment variables. | Glue to the surrounding toolchain. | P1 |
| ENV-06 | **Internationalization:** locale-aware formatting and translated UI and messages. | Global user base (the reference introductory course alone is offered in eight languages). | P2 |
| ENV-07 | **Accessibility:** screen-reader support, keyboard-only navigation, and data sonification. | Legal requirements and inclusive teams. | P1 |
| ENV-08 | **Integrated help and examples:** context-sensitive documentation and runnable examples. | Self-service learning, as reflected in the introductory course's "Obtaining Help" module. | P0 |
| ENV-09 | **Persistent settings,** with organization-level defaults. | Consistent configuration across a team. | P2 |
| ENV-10 | **Browser-based access and cloud storage:** the full environment in a web browser, cloud file storage synchronized with desktops, and a mobile companion app. | Zero-install use for education, quick access, and collaboration. | P1 |
| ENV-11 | **Platforms:** Windows, macOS (Intel and Apple Silicon), Linux, and browser. | Engineering organizations are heterogeneous. | P0 |

### 3.11 Scaling and deployment

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| SCALE-01 | **Parallel computing on one machine:** parallel loops, asynchronous tasks, and GPU-resident arrays. Reference: Parallel Computing Toolbox. | Exploit multicore CPUs and GPUs with minimal code change. | P1 |
| SCALE-02 | **Scale-out to clusters and cloud** with the same code. Reference: MATLAB Parallel Server. | Large studies, parameter sweeps, and big data. | P2 |
| DEP-01 | **Standalone desktop applications** that run without the authoring environment installed. Reference: MATLAB Compiler. | Distribute tools to non-users. | P1 |
| DEP-02 | **Libraries for other languages** (C/C++, Java, .NET, Python) generated from code. Reference: MATLAB Compiler SDK. | Embed algorithms in enterprise software. | P2 |
| DEP-03 | **Analytics server:** host functions as scalable, concurrent services for production systems. Reference: MATLAB Production Server. | Operationalize algorithms in business systems. | P2 |
| DEP-04 | **Web app server:** host interactive apps for browser users. Reference: MATLAB Web App Server. | Share tools across an organization without installs. | P2 |
| DEP-05 | **Report generation and database access.** References: MATLAB Report Generator, Database Toolbox. | Automated documentation and enterprise data connectivity. | P2 |

Generating code from the algorithm language (C/C++, GPU, HDL) is covered in §5.6.

### 3.12 AI assistance and agent integration

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| AI-01 | **In-product AI assistant** that writes, explains, and fixes code and answers questions grounded in documentation and the user's own files and models. References: MATLAB Copilot, Simulink Copilot. | Faster onboarding and productivity. This has become a market expectation in 2026. | P2 |
| AI-02 | **Agent integration over an open protocol (MCP):** external AI agents can start and stop the environment, run and check code, run tests, and drive simulations. Reference: MATLAB MCP Core Server (open source). | Lets general-purpose coding agents work with the platform instead of copy-pasting code. | P2 |
| AI-03 | **Agent skill packs:** curated domain guidance and tool bundles for agents (app building, code review, debugging, modeling). References: MATLAB Agentic Toolkit, Simulink Agentic Toolkit. | Keeps agent output consistent with platform conventions and engineering rigor. | P3 |

---

## 4. Part B: System modeling and simulation environment (Simulink-equivalent)

*Sources: S14–S26, S41, S42.*

**Purpose:** a graphical environment where a dynamic system is drawn as a hierarchical block diagram. The diagram *is* an executable mathematical model that can be simulated over time, analyzed, verified, and turned into code. It is tightly integrated with the numerical computing environment, which supplies parameters, algorithms, and post-processing.

### 4.1 Baseline: introductory-course parity (P0)

The reference vendor's free introductory course (about two hours) defines what a brand-new user expects to do in their first session. The new product should let a novice complete equivalent exercises with equal or less effort. The table maps each course module (titles only; no course content was used) to the required capabilities.

| Course module (reference) | Capability the new product must provide | Spec IDs |
|---|---|---|
| Course overview: running simulations | Open an example model, run it, see results | SIM-03, SIM-10 |
| Graphical environment: blocks and parameters; identifying blocks and signals | Add blocks from a library, connect them with signal lines, set parameters, identify what each element is | ED-01, ED-02, SIG-01 |
| Inspecting signals; scopes overview | Visualize signal values during and after a run | SIM-10, SIM-11 |
| Basic algorithms: math operators, basic logic, conditional statements | Build algorithms from arithmetic, logic, and comparison blocks, with switching and conditional execution | §4.4, BEH-02 |
| Obtaining help | Reach documentation for any block from the editor | ENV-08 |
| Project: automotive performance modes | Combine math and logic to implement mode-dependent behavior | §4.4 |
| Algorithm environment integration: workspace variables; embedded-function block | Use variables from the numerical environment as block parameters, and write a block's behavior as a text function | SIG-01, DD-01, EXTB-01 |
| Dynamic systems | Explain and represent systems whose output depends on state and time | CORE-01–03 |
| Discrete systems | Model sampled systems with delays and discrete states | CORE-02, §4.4 (discrete) |
| Continuous systems | Model ODE-based systems with integrators | CORE-02, §4.4 (continuous) |
| Simulation time | Set the run duration | SIM-02 |
| Projects: thermostat (discrete); falling-body dive (continuous) | Build complete small discrete and continuous models end to end | All of the above |

**Why:** first-session success drives adoption in universities and new teams. These exercises are the smallest coherent feature set that delivers a meaningful modeling experience.

### 4.2 Core concepts and semantics

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| CORE-01 | **Block diagram as executable mathematics:** blocks represent equations or operations, lines represent time-varying signals, and simulation computes all signals over time. | A visual language engineers already use on whiteboards becomes directly executable. | P0 |
| CORE-02 | **Multiple time domains in one model:** continuous time, discrete time at one or more sample rates, hybrid combinations, and event- or message-driven behavior. | Real systems mix physical dynamics (continuous) with digital controllers (discrete) and event logic. | P0 |
| CORE-03 | **States with initial conditions,** both continuous and discrete. | Dynamic behavior depends on memory of the past. | P0 |
| CORE-04 | **Virtual vs. computational blocks:** some blocks only organize the diagram (grouping, routing) and add no computation. | Lets users structure diagrams freely without affecting behavior or performance. | P1 |
| CORE-05 | **Model compile/update step before execution:** resolve and propagate signal attributes (data types, sizes, rates, units), fix execution order, and report inconsistencies, all with navigation back to the offending element. | Catches modeling errors before a long simulation runs. | P0 |
| CORE-06 | **Algebraic-loop detection and handling** (feedback paths with no delay or state). | These loops are a common modeling mistake and a source of slow or failed simulations. | P1 |
| CORE-07 | **Accurate handling of discontinuities:** the solver locates events such as contacts, switches, and saturation limits in time, including cases with many events in a short interval (for example a bouncing ball coming to rest). | Physical and control models are full of discontinuities, and missing them gives wrong answers. | P1 |
| CORE-08 | **Deterministic, documented execution order.** | Reproducible results, and a prerequisite for code generation and certification. | P0 |

### 4.3 Editor and modeling environment

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| ED-01 | **Graphical editor:** place, connect, auto-route, align, and format blocks; navigate hierarchy; search the model; undo and redo. | The primary authoring surface. | P0 |
| ED-02 | **Library browser and quick insert:** browse or search block libraries, or type in the canvas to add a block. | Fast model construction. | P0 |
| ED-03 | **Keyboard and mouse productivity:** shortcuts and gestures for common edits. | Expert efficiency. | P1 |
| ED-04 | **Annotations and in-model documentation:** text notes, documentation blocks, and automatically updated model information. | Models are long-lived engineering documents. | P1 |
| ED-05 | **Programmatic model API:** create, modify, connect, query, and configure model elements from scripts. | Automation, model generation, migration, and agent-driven workflows. | P1 |
| ED-06 | **Environment customization:** add or remove menu items and dialog content, and set display and autosave behavior. | Organization-specific workflows and standards. | P2 |
| ED-07 | **Model upgrade across releases,** plus saving to earlier release formats. | Long program lifecycles span many tool releases. | P1 |
| ED-08 | **Collaboration features:** templates for standardized starting points, print and export of diagrams, and protection of model content when sharing (run-only or obfuscated models). | Supplier/OEM exchange without exposing intellectual property. | P2 |
| ED-09 | **Model comparison and merge,** semantic rather than textual. | Team development under source control. | P1 |
| ED-10 | **Browser-based modeling** with the same editor in a web browser. | Teaching and zero-install access. | P2 |
| ED-11 | **Automatic diagram layout** for whole models and individual components, producing readable results for feedback loops and multi-rate structures. | Generated or refactored models must be reviewable without manual tidying. | P1 |
| ED-12 | **Canonical model format (RL-008):** models are authored and stored as versioned, human-readable, diffable text (TOML with an explicit schema version), with diagnostics that point at the offending line and a migration path between schema versions. Executable graph formats are build artifacts generated from it and never edited by hand. Importing the reference product's formats is a non-goal (§9 decision 2). | Source control, review, and reproducible builds need one authoritative, text-based source. | P0 |

### 4.4 Block library

**Purpose:** a comprehensive set of primitive building blocks so that most models need no custom code.

| Category | What it provides | Why | Pri |
|---|---|---|---|
| Commonly used | A curated shortlist of the most frequent blocks | Discoverability for new users | P0 |
| Sources | Constants, waveforms (sine, step, pulse, ramp, and so on), clocks, and signals loaded from the workspace or files | Drive models with test inputs | P0 |
| Sinks | Scopes, numeric displays, logging to the workspace or files, and output ports | Observe and record results | P0 |
| Math operations | Gain, sum, product, trigonometric and other math functions, min/max, absolute value, and similar | Express algebraic relationships | P0 |
| Continuous | Integrators, derivatives, transfer functions, state-space, transport delay, and PID controllers | Model continuous-time dynamics | P0 |
| Discrete | Unit delays, discrete integrators, discrete filters and transfer functions, and zero-order hold | Model sampled/digital systems | P0 |
| Discontinuities | Saturation, dead zone, rate limiter, relay, backlash, quantizer, and Coulomb friction | Model real-world nonlinear limits | P1 |
| Logic and bit operations | Logical and relational operators, edge detection, bit manipulation, and comparisons to constants | Decision logic and embedded bit-level work | P0 |
| Lookup tables | 1-D to N-D tables with interpolation and extrapolation, and pre-lookup indexing | Represent empirically measured nonlinearities (a mainstay of automotive calibration) | P1 |
| Matrix operations | Transpose, concatenate, multiply, invert, cross product, and so on | Vector and matrix algorithms | P1 |
| Signal routing | Multiplex and demultiplex, bus creation and selection, switches, selectors, goto/from, and merge | Organize data flow and reduce wiring | P0 |
| Signal attributes | Data-type conversion, rate transition, unit conversion, and signal specification | Make interfaces explicit and convert safely | P1 |
| Ports and subsystems | Input/output ports, subsystems, referenced models, and conditional and iterative execution containers | Hierarchy and control of execution | P0 |
| Messages and events | Send, receive, queue, and event-triggered blocks | Asynchronous, message-based architectures | P2 |
| Model verification | Assertions and static or dynamic range checks during simulation | Embed checks in the design itself | P1 |
| Model-wide utilities | Model information, documentation, and data-type display | Documentation and inspection | P2 |
| Dashboard | Interactive controls (knobs, sliders, switches, buttons) and displays (lamps, gauges) bound to model parameters and signals | Operate a simulation like an instrument panel | P1 |
| Customizable dashboard | Dashboard elements whose appearance can be designed to match a real control panel | Realistic operator interfaces for demos and testing | P3 |
| Date and time | Simulation date-time clock and conversions | Calendar-aware simulations (scheduling, energy, finance) | P3 |
| String | String constants, composition, parsing, and conversion | Text-based protocols and diagnostics | P2 |
| User-defined functions | Blocks whose behavior is written in the algorithm language or C, or through a native block API | Extend beyond the built-in blocks (see §4.11) | P0 |
| Additional math and discrete | Increment/decrement, direct-form filter structures | Specialized embedded arithmetic | P3 |

### 4.5 Architecture and hierarchy

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| ARCH-01 | **Subsystems:** group blocks into a single block, either purely visual or executed as an indivisible unit. | Manage visual complexity and mirror real system decomposition. | P0 |
| ARCH-02 | **Libraries:** reusable blocks and subsystems whose instances stay linked to the master copy and update when it changes. | One source of truth for shared components. | P1 |
| ARCH-03 | **Model references:** whole models stored in separate files and used as blocks in other models, compiled independently and incrementally. | Parallel team development, unit testing per component, and scalability to very large systems. | P1 |
| ARCH-04 | **Variants:** alternative implementations of a component that are selected by configuration, without duplicating the model, plus a manager that defines, validates, and reduces valid variant combinations. | Product lines (market, trim level, hardware revision) from a single model. | P1 |
| ARCH-05 | **Data stores:** shared memory accessible across the hierarchy. | Model global state that a signal-flow structure can't express. | P1 |
| ARCH-06 | **Composite interfaces:** structured signals (buses) and grouped messages at component boundaries. | Clean, stable interfaces with far less wiring. | P1 |
| ARCH-07 | **Component-type guidance:** tooling and guidance on which componentization mechanism suits which goal (reuse, team split, performance, code structure). | Users otherwise pick the wrong mechanism and pay later. | P2 |
| ARCH-08 | **Signal identity is preserved during restructuring:** grouping, ungrouping, and moving blocks between components keep signal names, logging settings, and links to results on both sides of every boundary. Name conflicts that restructuring creates are reported as errors, never resolved by silent renaming (SIG-09). | Refactoring must not silently break analysis scripts or tests. | P1 |

### 4.6 Behavior modeling

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| BEH-01 | **Equation-level modeling:** differential, difference, algebraic, and differential-algebraic equations. | Faithful representation of first-principles physics. | P0 |
| BEH-02 | **Conditionally executed subsystems:** run only when enabled, on a trigger edge, on an explicit function call, or as the selected branch of an if or switch-case. | Mode-dependent behavior and efficient generated code. | P0 |
| BEH-03 | **Iterator subsystems:** repeat a subsystem a fixed or conditional number of times per step, or once per element of an array. | Algorithms with loops inside a single time step. | P1 |
| BEH-04 | **Callable functions within a model hierarchy,** with callers anywhere in the hierarchy. | Reuse logic without wiring, and model client/server software patterns. | P1 |
| BEH-05 | **Software component design for service-oriented architectures:** client/server and publish/subscribe interfaces, simulation, and deployment. | Modern automotive and robotics software is service-oriented. | P2 |
| BEH-06 | **Timing and scheduling:** explicit rates, priorities, and partitions; models whose entry points are called by an external scheduler; and a schedule editor. | Matches how embedded software is actually executed by an RTOS. | P2 |
| BEH-07 | **Initialize, reset, and terminate events** with user-defined behavior. | Models must match the startup, reset, and shutdown behavior of real software. | P2 |
| BEH-08 | **Message-based communication** between components (queued, asynchronous). | Model networks, middleware, and event-driven software. | P2 |
| BEH-09 | **Lookup-table-based nonlinearity** (see §4.4), including shared pre-lookup across tables. | Efficient calibration-driven designs. | P1 |
| BEH-10 | **Concurrency modeling** for multicore processors and FPGAs, including partitioning a model across cores. | Performance on modern embedded hardware. | P3 |
| BEH-11 | **Real-world nonlinear phenomena:** friction, gear slip and backlash, hard stops. | Controllers must be designed against realistic plants. | P1 |

### 4.7 Signals, parameters, states, and configuration

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| SIG-01 | **Block parameters as expressions** referencing workspace variables, tunable between and during simulations. | Separate design data from structure, and support parameter studies. | P0 |
| SIG-02 | **Signal properties:** names, data types, dimensions, complexity, design minimum/maximum, and logging flags. | Explicit interfaces and automated range checking. | P1 |
| SIG-03 | **Initialization of signals and discrete states.** | Correct start-up behavior. | P1 |
| SIG-04 | **Physical units on signals** with consistency checking and automatic conversion. | Unit mismatches are a classic, costly class of defect. | P1 |
| SIG-05 | **Sample time:** specify, inherit, and propagate rates (discrete, continuous, hybrid, constant), with a color-coded display and legend. | Multi-rate systems are the norm in embedded control. | P0 |
| SIG-06 | **Data types:** all built-in numerics, Boolean, fixed-point, enumerations, structured bus types, strings, and user-defined aliases. | Simulate with the exact types the target will use. | P1 |
| SIG-07 | **Callbacks** on model, block, and port events (load, open, initialize, start, stop, close). | Automate setup and enforce conventions. | P1 |
| SIG-08 | **Configuration sets:** named, shareable bundles of model settings (solver, diagnostics, code generation) that can be referenced by many models. | Consistent settings across a program, and quick switching between profiles. | P1 |
| SIG-09 | **Identifier contract (RL-010):** identifiers follow the deployment target's rules. For the middleware target that means 1–24 characters from `a-z0-9_`. Every identifier that becomes a deployment channel **must** comply, and violations, and duplicates after components are flattened, are errors with the model location. They are never renamed silently. All other identifiers **should** comply. | Names must survive unchanged from model to signed payload to test record. | P0 |

### 4.8 Design data management

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| DD-01 | **Multiple data scopes** (global workspace, model-private workspace, external files, dictionaries) with defined rules for which definition a name resolves to. | Small projects stay simple, and large ones avoid name collisions. | P1 |
| DD-02 | **Data dictionary:** a persistent store of parameters, types, signals, and enumerations, with change tracking and revert, hierarchical referenced dictionaries, links to libraries, and import/export. | Single source of truth for design data, under configuration management. | P1 |
| DD-03 | **Architectural data:** shared interface definitions, types, and constants used across components and architecture models. | Consistent interfaces across teams and tools. | P2 |
| DD-04 | **External file adapters:** user-defined readers that load parameter sets from custom file formats into a simulation. | Integrate with existing calibration and configuration systems. | P2 |
| DD-05 | **Data objects:** parameter, signal, and state objects carrying type, range, units, description, and code-generation storage properties. | Rich metadata that drives both simulation and code. | P1 |
| DD-06 | **Uniform programmatic data API** across all storage locations. | Automation regardless of where data lives. | P2 |
| DD-07 | **Data usage browser:** find where a variable is used, find unused variables, and rename everywhere. | Maintenance of large models. | P1 |

### 4.9 Simulation execution, visualization, and debugging

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| SIM-01 | **Fixed-step solvers (RL-005):** explicit fixed-step integrators, including classical 4th-order Runge–Kutta, plus discrete-only execution, with sampled components running at whole multiples of the base step. *(v0.1 bundled variable-step solvers here; they are now SIM-15.)* | Fixed-step is what code generation, real-time execution, HIL, and reproducible acceptance tests need, matching common industry practice for deployable models. | P0 |
| SIM-02 | **Simulation conditions:** start and stop time, step sizes, tolerances, initial conditions, and choice of input data set. | Control of the experiment. | P0 |
| SIM-03 | **Interactive simulation:** run, pause, stop, step forward and back, and pace simulation to wall-clock time. | Exploration and demonstrations. | P0 |
| SIM-04 | **Programmatic and batch simulation,** with per-run overrides of parameters, inputs, and settings that leave the model file untouched. | Automation, testing, and design studies. | P1 |
| SIM-05 | **Operating points:** save the complete simulation state and later resume from it or start new runs from it. | Skip long warm-up phases, and reproduce exact conditions. | P1 |
| SIM-06 | **Many-run studies:** parameter sweeps and Monte Carlo analysis, executed in parallel on local cores or clusters. | Robustness and sensitivity analysis. | P1 |
| SIM-07 | **Accelerated execution modes** that trade build time for faster runs. | Long or repeated simulations. | P1 |
| SIM-08 | **External inputs:** root-level inputs from data sets, files, or workspace variables, and an editor for authoring input scenarios. | Repeatable, scenario-based testing. | P1 |
| SIM-09 | **Outputs and logging:** signal, state, and output logging to memory or file, streaming, and a single structured results object per run. **Decimation policy (RL-004):** display and streaming may decimate. Metrics and verdicts are always computed from full-rate host traces, and logs recorded on a target are diagnostic only. | Post-processing and evidence that is never biased by decimation. | P0 |
| SIM-10 | **Live visualization:** time-domain scopes, XY and spectrum views, numeric displays, and dashboards. | Immediate feedback while modeling. | P0 |
| SIM-11 | **Simulation data inspector:** browse, plot, and compare signals and whole runs, with tolerances, and export. | Regression comparison and debugging. | P1 |
| SIM-12 | **Debugging:** breakpoints on blocks, signal conditions, or time; stepping through block execution; and a diagnostics viewer that navigates to the source of errors and warnings. | Find modeling errors efficiently. | P1 |
| SIM-13 | **Performance analysis:** simulation profiler and an advisor that recommends settings for speed. | Large models must stay usable. | P2 |
| SIM-14 | **Edit-time model checking:** an advisor that runs configurable checks against the model and suggests fixes. Extended in §5.7. | Catches issues before simulation. | P1 |
| SIM-15 | **Variable-step and implicit solvers:** variable-step explicit and implicit (stiff) integrators with error control and automatic selection guidance, for exploration on the host. Not used for acceptance goldens or deployment. | Stiff and physical models, and accuracy studies. | P2 |

### 4.10 Large-scale integration and co-simulation

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| INT-01 | **Import of Functional Mock-up Units** (FMI standard), both model-exchange and co-simulation. | Industry-standard exchange with third-party modeling tools. | P1 |
| INT-02 | **Integration of external code** (C/C++, Python, Fortran, and, per current reference documentation, Rust) as model components. | Reuse existing algorithms and libraries. | P1 |
| INT-03 | **Co-simulation with external tools,** including numerical compensation at the coupling boundaries. | Couple best-in-class domain simulators while keeping results accurate. | P2 |
| INT-04 | **System assembly and compilation** of very large models built from heterogeneous components. | Full-system (virtual vehicle, aircraft) simulation. | P2 |
| INT-05 | **Use of protected supplier models** as components. | OEM–supplier collaboration without exposing intellectual property. | P2 |
| INT-06 | **Export of models as FMUs.** Reference: Simulink FMU Builder. | Deliver models to customers using other tools. | P2 |

### 4.11 Extensibility: custom blocks and blocksets

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| EXTB-01 | **Blocks authored in the algorithm language:** a function block, plus a class-based "system object" pattern for stateful algorithms usable both in code and in models. | The fastest path from algorithm to model component. | P0 |
| EXTB-02 | **Blocks authored in C/C++** through a native block API, including wrapping legacy code. | Performance, hardware drivers, and legacy reuse. | P1 |
| EXTB-03 | **Masks:** custom parameter dialogs, icons, port labels, initialization logic, and hidden internals for any block or subsystem. | Professional, reusable components that look and behave like built-ins. | P1 |
| EXTB-04 | **Blockset authoring and lifecycle:** design, test, document, package, and distribute a library of custom blocks as one managed unit. | Organizations build internal domain libraries. | P2 |

### 4.12 Hardware support

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| HW-01 | **One-click deployment to low-cost boards** (for example Arduino and Raspberry Pi class devices), with live monitoring and parameter tuning while the code runs on the board. | Education, makers, and fast prototyping. | P2 |
| HW-02 | **Microcontroller-specific blocksets** with peripheral driver blocks (ADC, PWM, communications) for popular MCU families. | Production embedded targets need peripheral access from the model. | P2 |

### 4.13 Modeling guidelines and qualification

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| GL-01 | **Built-in modeling guideline sets** for architecture, design, and configuration, including industry-consortium style guidelines and high-integrity rule sets. | Consistency, readability, and safe code generation. | P2 |
| GL-02 | **Tool qualification support** (see §5.10). | Required in regulated industries. | P2 |

---

## 5. Part C: Model-Based Design lifecycle extensions

These capabilities are sold as add-ons in the reference product family, but together they make up the "Model-Based Design" value proposition. For a clean-room product aimed at model-based engineering, most of them are core differentiators, not optional extras.

### 5.1 State machines and decision logic (Stateflow-equivalent)

*Sources: S27, S43.*

**Purpose:** a graphical language for event- and mode-driven logic (states, transitions, flow charts, tables) that runs inside the block-diagram environment or on its own.

**Why:** supervisory control, operating-mode management, task scheduling, fault detection and recovery, communication protocols, user-interface logic, and hybrid (continuous plus switching) systems are awkward or unreadable as pure signal-flow diagrams.

#### 5.1.1 Baseline: introductory-course parity (P0)

| Course module (reference, titles only) | Capability required | Spec IDs |
|---|---|---|
| State machines; running a chart | Create a chart inside a model, simulate it, watch the active state | SM-01, SM-05 |
| Creating charts: editor; transitions, conditions, states; temporal logic; default transitions and unreachable states | Draw states and guarded transitions, use time-based conditions, mark the initial state, get warnings for unreachable states | SM-01, SM-02, SM-06 |
| Symbols and data: chart data; symbols pane; inputs, outputs, and the host model | Declare chart variables with scope (input, output, local, constant, parameter) and connect them to the host diagram | SM-08 |
| Chart actions: entry/during/exit actions | Run actions when a state is entered, while it stays active, and when it exits | SM-03 |
| Chart execution in the host model | Understand when and how often a chart executes relative to the model | SM-09 |
| Project: robotic vacuum supervisory control | Build complete mode logic | All of the above |
| Flow charts | Express common decision and loop patterns graphically, without states | SM-04 |
| Functions: graphical functions; algorithm-language functions inside charts | Reuse logic inside charts | SM-10 |
| Chart hierarchy | Nest states (superstates) for organization | SM-01 |
| Project: robotic vacuum driving modes | Hierarchical mode logic | All of the above |

#### 5.1.2 Capabilities

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| SM-01 | **Hierarchical state charts:** nested (OR) states and concurrently active (AND/parallel) states, with history to resume a previously active substate. | Compact representation of complex modal behavior without state explosion. | P0 |
| SM-02 | **Transitions with events, guard conditions, actions, and temporal operators** ("after N seconds", "on every N ticks", durations). | Time- and event-driven logic is the core of supervisory control. | P0 |
| SM-03 | **State actions** on entry, while active, and on exit, plus actions on transitions. | Precise control of side effects. | P0 |
| SM-04 | **Flow charts** (graphical decision trees and loops built from junctions and transitions). | Readable stateless decision logic. | P1 |
| SM-05 | **Execution animation and debugging:** highlight active states and transitions during simulation; breakpoints; inspect chart data. | Logic errors are visible immediately. | P0 |
| SM-06 | **Edit-time and run-time consistency checks:** unreachable states, conflicting or non-deterministic transitions, missing defaults, data range violations. | Catch logic defects before implementation. | P1 |
| SM-07 | **Tabular forms:** state-transition tables and truth tables that are equivalent to, and convertible to, executable logic. | Some engineers and reviewers prefer tables, and tables make completeness easy to check. | P1 |
| SM-08 | **Typed, scoped chart data** connected to the host model's signals and parameters. | Clean integration with the rest of the design. | P0 |
| SM-09 | **Clear execution semantics relative to the host model:** trigger by sample time, input events, or function calls; deterministic transition evaluation order. | Determinism is required for code generation and certification. | P0 |
| SM-10 | **Functions within charts:** graphical functions, algorithm-language functions, and calls to model-level functions. | Reuse and readability. | P1 |
| SM-11 | **Standalone execution** of charts as objects from the algorithm language, outside any block diagram. | Use state-machine logic in scripts, apps, and tests. | P2 |
| SM-12 | **Code generation** from charts as part of model code generation (§5.6). | The logic ships as production code. | P2 |
| SM-13 | **Behavior across domains:** charts can drive or be driven by continuous dynamics (hybrid systems), physical models, and message-based components. | Real systems mix all of these. | P1 |

### 5.2 Discrete-event simulation (P3)

*Source: S41 (catalog listing for SimEvents).*

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| DES-01 | **Entity-flow modeling:** generate entities, queue them, serve them, route them, and share resources, all in combination with time-based models. | Model throughput, latency, and resource contention in communication networks, computing architectures, logistics, and operations. | P3 |

### 5.3 Physical (acausal) modeling (Simscape-equivalent)

*Sources: S28, S41.*

**Purpose:** build plant models by connecting physical components the way they are connected in reality (a schematic), not by deriving signal-flow equations by hand.

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| PHY-01 | **Physical-connection modeling:** components connect through conserving ports with no input/output direction, and the tool derives and solves the system equations. | Engineers think in schematics. Hand-derived equations are slow to build and fragile under change. | P1 |
| PHY-02 | **Multidomain foundation library:** electrical, mechanical translational and rotational, hydraulic and fluid, thermal, magnetic, and related elementary components and sources. | Most products are multidomain (for example electric motor + gearbox + cooling). | P1 |
| PHY-03 | **Text-based component and domain authoring language** with physical units, for custom components, domains, and libraries. | Domain experts can build proprietary components that behave like built-ins. | P2 |
| PHY-04 | **Unit-aware parameterization** using variables and expressions from the numerical environment. | Correctness and design studies. | P1 |
| PHY-05 | **Fault modeling:** add fault behaviors (opens, shorts, degradation, leaks) to components and trigger them by time or condition. | Fault-detection design and safety analysis. | P2 |
| PHY-06 | **Physical-network simulation support:** variable initialization with priorities and targets, solver choices tuned for physical networks, and logging and inspection of internal physical variables. | Physical models are stiff and hard to initialize. Users need control and insight. | P1 |
| PHY-07 | **Mixing paradigms:** physical networks, signal-flow diagrams, and state charts in one model, with converters at the boundaries. | Plant (physics) and controller (signals and logic) are designed together. | P1 |
| PHY-08 | **Real-time capability and code generation** for physical models. | Run the plant model on HIL rigs (§5.8). | P2 |
| PHY-09 | **Performance tooling** for large physical models: compile and simulation speed-ups and diagnostics. | Full-vehicle and full-plant models are large. | P2 |
| PHY-10 | **Domain extensions** (reference add-ons): batteries (cells, packs, management systems), drivelines (gears, clutches, tires, engines), electrical and power electronics (machines, converters, grids), fluids (thermal liquid, gas, moist air, two-phase), and 3-D multibody mechanics with CAD import and 3-D visualization. | High-value industry domains (EV, aerospace, energy, robotics). | P3 |

### 5.4 Systems engineering, requirements, variants, and safety

*Sources: S37, S38, S41.*

#### 5.4.1 Architecture modeling (System Composer-equivalent)

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| SE-01 | **Architecture models:** components, ports, connectors, and typed interfaces, authored directly, imported from other tools, or derived from existing detailed models. | System-level design comes before detailed design, and the two must stay consistent. | P2 |
| SE-02 | **Multiple architecture models and allocations between them** (for example functional → logical → physical). | Standard model-based systems engineering (MBSE) practice. | P2 |
| SE-03 | **Behavior specification:** sequence diagrams, activity diagrams, and state charts at the architecture level, linked to detailed models (signal-flow, physical, state-machine). | Specify and simulate intended interactions early. | P2 |
| SE-04 | **Stereotypes/profiles:** user-defined metadata (mass, power, cost, latency, and so on) attached to elements, with scripted analyses (roll-ups, trade studies). | Quantitative architecture decisions. | P2 |
| SE-05 | **Custom views:** filtered or grouped viewpoints of a large architecture for specific concerns. | Different stakeholders need different slices. | P2 |
| SE-06 | **Specification and ICD generation;** tabular import/export; interoperability with **SysML v2**. | Deliverables for customers and suppliers, plus standards-based exchange. | P2 |
| SE-07 | **Software architecture modeling,** including AUTOSAR classic/adaptive compositions; defining and simulating function execution order; generating code from the architecture. | Bridges systems engineering and embedded software. | P2 |
| SE-08 | **Compare and merge of architecture models** under source control. | Team development. | P2 |

#### 5.4.2 Requirements (Requirements Toolbox-equivalent)

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| REQ-01 | **Author requirements** with rich text and custom attributes, or **import** them from external requirements-management tools and keep them synchronized. | Requirements live in many tools, and engineers need them next to the design. | P2 |
| REQ-02 | **Bidirectional links** from requirements to code, model elements, architecture elements, and tests, created by drag-and-drop or programmatically. | Traceability is mandatory in regulated development. | P2 |
| REQ-03 | **Traceability analysis:** traceability matrix, traceability diagram, in-model highlighting of linked and unlinked elements, gap reports, and change-impact flags when a requirement changes. | Shows what is unimplemented or untested and what a change affects. | P2 |
| REQ-04 | **Formalized requirements tables** that can be analyzed for consistency and completeness, and used to generate tests. | Catches requirement defects (gaps, contradictions) before design. | P2 |
| REQ-05 | **Verification status roll-up** from linked test results. | One view of what is verified. | P2 |
| REQ-06 | **Compare, merge, export, and report** on requirements and links. | Review and audit deliverables. | P2 |
| REQ-07 | **Requirement references embedded as comments in generated code.** | Code reviewers can trace code back to its requirement. | P2 |

#### 5.4.3 Variants and fault analysis

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| VAR-01 | **Variant configuration management:** define named variant configurations, validate them, and produce a reduced model containing only the selected variant. Reference: Simulink Variant Manager. | Product-line engineering, and delivering only the relevant variant to suppliers. | P2 |
| FA-01 | **Fault analysis:** define and inject faults into models without modifying the design, simulate their effects, and support safety analyses such as FMEA. Reference: Simulink Fault Analyzer. | ISO 26262 / ARP 4761-style safety work needs evidence of fault effects. | P2 |

### 5.5 Control design and analysis

*Sources: S40, S41.*

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| CTRL-01 | **Operating-point search (trimming):** find steady-state conditions that meet given specifications, or capture them from simulation. | Controllers are designed around operating points. | P2 |
| CTRL-02 | **Exact linearization** of nonlinear models at chosen operating points, including viewing linear characteristics during simulation. | Classical and modern control design both need linear models. | P2 |
| CTRL-03 | **Frequency-response estimation** from simulation or from a physical plant, including embedded real-time estimators. | Works when a model can't be linearized analytically, or when only hardware is available. | P2 |
| CTRL-04 | **Automatic controller tuning** for SISO and MIMO architectures, including PID and gain-scheduled controllers, plus PID autotuners deployable to embedded code. | Faster, more repeatable tuning than manual iteration. | P2 |
| CTRL-05 | **Advanced control algorithm blocks:** nonlinear, adaptive, and data-driven methods (for example sliding-mode, iterative learning, active disturbance rejection), plus constraint-enforcement to keep actions within safe limits. | Modern control needs beyond PID. | P3 |
| CTRL-06 | **Design optimization:** estimate model parameters from test data, and optimize design parameters to meet time- and frequency-domain requirements. Reference: Simulink Design Optimization. | Calibrated plant models and optimized designs. | P3 |
| CTRL-07 | **Control-theory toolbox capabilities:** LTI models, analysis plots, system identification, model predictive control, robust control, fuzzy logic, and reinforcement learning (see §6). | Complete control-engineering toolkit. | P3 |

### 5.6 Code generation

*Sources: S29–S32, S15, S41.*

**Purpose:** turn validated models and algorithm code into software or hardware descriptions automatically, so that what was simulated is what ships.

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| CG-01 | **General C/C++ generation from models, charts, and algorithm functions,** for simulation acceleration, rapid prototyping, HIL, and standalone execution, with live tuning and monitoring of running code from the editor. | Removes hand-coding. The same model is reused on many targets. | P2 |
| CG-02 | **Production embedded C/C++:** compact, readable, efficient code, with precise user control over generated function signatures, file partitioning, data placement and naming, and integration with existing code, data types, and calibration parameters. | Production code must fit memory and timing budgets and integrate into existing software. | P2 |
| CG-03 | **Industry standards in generated code and artifacts:** AUTOSAR software components, MISRA C compliance, ASAP2 calibration description files, and DDS middleware integration. | Required by automotive and other ecosystems. | P2 |
| CG-04 | **Traceability and reports:** bidirectional navigation between model elements and generated code lines, plus code-generation reports. | Reviews and certification evidence. | P2 |
| CG-05 | **Portability and target support:** code compiles on any processor, with optional hardware-specific optimizations, device drivers, and third-party toolchain integration for building and deploying. | Customers use many processors and compilers. | P2 |
| CG-06 | **Cross-release integration:** combine code generated by earlier tool releases with code from the current release. | Long programs can't regenerate everything on every upgrade. | P3 |
| CG-07 | **C/C++ from the algorithm language:** libraries, executables, and native acceleration modules for use back in the environment; supports most of the language and many toolbox functions; multicore and SIMD optimizations; calls to optimized libraries. Reference: MATLAB Coder. | Algorithms written as code reach embedded targets too. | P2 |
| CG-08 | **Numeric conversion:** automated conversion of floating-point designs to fixed-point or single precision, with range analysis and error measurement. Reference: Fixed-Point Designer. | Low-cost hardware lacks double-precision floating point. | P2 |
| CG-09 | **GPU (CUDA) code generation.** Reference: GPU Coder. | Perception and AI workloads on embedded GPUs. | P3 |
| CG-10 | **HDL generation:** synthesizable Verilog, SystemVerilog, and VHDL from models, charts, and functions; high-level-synthesis code; IP-core generation and board integration for major FPGA vendors; speed, area, and power optimizations; pre-synthesis resource estimates; model-to-HDL traceability; HDL co-simulation and verification. References: HDL Coder, HDL Verifier. | FPGA/ASIC design from the same validated model (DO-254 for airborne hardware). | P3 |
| CG-11 | **PLC code generation** (IEC 61131-3 languages). Reference: Simulink PLC Coder. | Industrial automation targets. | P3 |
| CG-12 | **Deep-learning network code generation,** including networks imported from common frameworks. | Deploying AI to embedded targets. | P3 |
| CG-13 | **Numerical equivalence testing** of generated code against the model (SIL and PIL execution). | Proves the generated code behaves like the simulation. | P2 |
| CG-14 | **Code generator defect transparency:** a public, searchable list of known defects that can produce incorrect code. | Users of safety-critical code generators need to assess tool risk, and the reference vendor treats this list as part of the documentation. | P2 |
| CG-15 | **Code protection and packaging:** package generated code with dependencies, relocate it, and protect it for delivery. | Supplier delivery and build reproducibility. | P2 |
| CG-16 | **WASM payload generation (RL-006):** generate a signed-deployable WebAssembly payload for the middleware platform (payload ABI 10) from models and charts. It exports `init` and `tick`, imports only what it uses, has bounded execution per tick (no unbounded loops, no allocation after `init`), is deterministic, traces to model blocks, and evaluates math with kernels shared with the reference simulation, so the generated code can be bit-exact with it. Detailed requirements are TGT-04 to TGT-06 and TGT-14 in the companion document. C/C++ parity (CG-01/02) is deferred, at P2. | This is the product's actual deployment target, and the first code generator it needs. | P1 (in v1 scope) |

### 5.7 Verification, validation, and test

*Sources: S33–S36, S15, S41.*

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| VV-01 | **Test harnesses** that isolate a component under test without modifying the design model. | Unit testing of model components while the design stays clean. | P2 |
| VV-02 | **Test types:** simulation tests, baseline (golden-result) tests, and equivalence (back-to-back) tests between model and code or between two configurations. | Regression and code-equivalence evidence. | P2 |
| VV-03 | **Execution modes:** model, SIL, PIL, and real-time HIL, all reusing the same test case. | Test once, verify at every stage. | P2 |
| VV-04 | **Test authoring:** step-based test sequences, a text-based language for temporal assessments tied to requirements, and inputs, expected outputs, and tolerances from spreadsheets. | Requirements-based testing at scale. | P2 |
| VV-05 | **Observers:** monitor any internal signal from test logic without changing the model or its interface. | White-box testing without design pollution. | P2 |
| VV-06 | **Test management:** organize suites, run them in parallel or in CI, view and debug results, generate reports, and archive results. | Repeatable, auditable verification. | P2 |
| VV-07 | **Coverage measurement:** decision, condition, MC/DC, and relational-boundary coverage for models, custom code, and generated code; aggregation across runs; highlighting in the model; filtering with justification; tracing to tests and requirements. | Shows how complete the testing is. MC/DC is mandated for the highest safety levels. | P2 |
| VV-08 | **Formal verification:** prove the absence of design errors (integer overflow, division by zero, out-of-bounds access, dead logic), prove functional and safety properties, produce counterexample test cases, check requirements for consistency, and generate tests that achieve coverage targets. | Exhaustive assurance beyond what testing can show. | P2 |
| VV-09 | **Standards and guideline checking:** checks for high-integrity standards (ISO 26262, DO-178C, DO-254, IEC 61508, ISO 25119, IEC 62304, EN 50716), consortium modeling guidelines, and secure-coding standards (CERT C, CWE, ISO/IEC TS 17961); custom checks; issues highlighted in the editor as users work. | Compliance evidence and early defect prevention. | P2 |
| VV-10 | **Metrics and dashboards:** size, complexity, guideline compliance, and verification and test status across a project. | Project management and certification readiness. | P2 |
| VV-11 | **Refactoring:** detect duplicated model patterns (clones), replace them with reusable components, and reduce complexity. | Maintainability of large model bases. | P3 |
| VV-12 | **Model slicing:** isolate the portion of a model that affects a chosen behavior and extract it as a simplified standalone model. | Debugging large models. | P3 |
| VV-13 | **Static code analysis:** bug finding, proof of absence of run-time errors, code testing, IDE-integrated as-you-code checking, server/CI deployment, and Ada support. Reference: Polyspace family. | Verifies both hand-written and generated code. | P3 |
| VV-14 | **Automated generated-code review:** independently verify that generated code structurally matches the model. Reference: Simulink Code Inspector. | Replaces manual code review for certification credit. | P3 |
| VV-15 | **Algorithm-language test tooling:** test management, coverage, and equivalence testing for code-based (non-model) projects. Reference: MATLAB Test. | The same rigor for code-centric teams. | P2 |

### 5.8 Real-time simulation and hardware-in-the-loop

*Sources: S39, S15, S41.*

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| RT-01 | **One-click deployment** of a model to a real-time target computer with I/O hardware. | Shortens the path from simulation to lab. | P2 |
| RT-02 | **Rapid control prototyping:** run a controller model in real time against the real plant. | Validate control strategies before production hardware exists. | P2 |
| RT-03 | **Hardware-in-the-loop:** run a plant model in real time against the real embedded controller. | Test production ECUs safely and repeatably, including fault and edge cases. | P2 |
| RT-04 | **Instrumentation:** live signal monitoring, logging, streaming, and parameter tuning, through the editor, scripts, or custom instrument-panel apps. | Lab engineers interact with running tests. | P2 |
| RT-05 | **Test automation and CI integration** for real-time tests. | HIL regression in pipelines. | P2 |
| RT-06 | **Standalone target operation,** independent of the development host. | Long-running rigs and field use. | P3 |
| RT-07 | **On-target profiling and tracing.** | Find timing overruns and optimize. | P3 |
| RT-08 | **Desktop real-time execution** on the development PC with I/O boards (soft real-time). Reference: Simulink Desktop Real-Time. | A low-cost entry point for labs and education. | P3 |
| RT-09 | **Virtual ECUs and virtual vehicles:** SIL/PIL configurations that stand in for hardware as software matures. | Shift-left validation before hardware exists. | P2 |

*Note:* the reference product pairs its real-time offering with a specific third-party hardware vendor. The new product needs its own hardware strategy (open target support, partners, or both). See §9.

### 5.9 Simulation deployment, digital twins, and visualization

*Sources: S15, S29, S41.*

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| SD-01 | **Standalone simulation apps and web apps** that run models without the authoring environment. Reference: Simulink Compiler. | Share simulations with customers, operators, and other teams. | P2 |
| SD-02 | **Model export as FMUs** (see INT-06). | Tool-neutral model delivery. | P2 |
| SD-03 | **Digital twins:** task-specific model representations maintained across the lifecycle and connected to operational data. | Predictive maintenance, virtual commissioning, and operations optimization. | P3 |
| SD-04 | **3-D visualization of simulations,** plus **driving scene and scenario authoring.** References: Simulink 3D Animation, RoadRunner. | Communicating results, and generating test scenarios for automated driving. | P3 |

### 5.10 Certification and tool qualification

*Sources: S33–S37, S30, S32, S41.*

| ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| CERT-01 | **Qualification kits** for each tool that generates or verifies safety-related artifacts: qualification plans, test suites, procedures, and evidence. Targets are DO-178C/DO-330/DO-254 (aerospace) and IEC 61508/ISO 26262 (industrial and automotive). | In regulated programs a code generator or verification tool must be qualified, or every output needs full manual verification. Qualification is often a purchase prerequisite. | P2 |
| CERT-02 | **Workflow guidance** mapping tool features to standard objectives (which activity satisfies which clause). | Reduces the certification effort and audit risk for customers. | P2 |

---

## 6. Part D: Domain ecosystem (P3)

*Source: S41.*

The reference vendor sells more than 100 add-on products. They aren't individually in scope for the core product, but they show **what customers expect the platform to be able to host**, so the plug-in architecture, data types, and block APIs need to support them. Each row is one product family.

| Family | What it provides | Why customers need it | Reference products (traceability only) |
|---|---|---|---|
| Parallel and cloud computing | Multicore, GPU, cluster, and cloud execution | Speed and scale | Parallel Computing Toolbox, MATLAB Parallel Server |
| AI, statistics, and data science | Deep learning (design, train, import, compress), classical machine learning, statistics, curve fitting, text analytics | Data-driven models and embedded AI | Deep Learning, Statistics and Machine Learning, Curve Fitting, Text Analytics toolboxes |
| Math and optimization | Linear, nonlinear, integer, and global optimization; symbolic math; PDEs and finite elements; geospatial mapping | Design optimization, analytical derivations, field problems | Optimization, Global Optimization, Symbolic Math, PDE, Mapping toolboxes |
| Signal processing | Signal analysis and filter design, streaming DSP, audio, wavelets, DSP for FPGAs | Sensors, audio, vibration, communications front ends | Signal Processing, DSP System, Audio, Wavelet toolboxes, DSP HDL Toolbox |
| Image processing and computer vision | Image processing, vision algorithms, point clouds, visual inspection, medical imaging, vision for FPGAs, camera acquisition | Perception, inspection, medical devices | Image Processing, Computer Vision, Point Cloud, Visual Inspection, Medical Imaging, Vision HDL, Image Acquisition |
| Control systems | Linear control design, system identification, robust control, model predictive control, fuzzy logic, reinforcement learning, motor control, predictive maintenance | Closed-loop design for every industry | Control System, System Identification, Robust Control, MPC, Fuzzy Logic, Reinforcement Learning toolboxes, Motor Control Blockset, Predictive Maintenance Toolbox |
| Wireless communications | Physical-layer and standards-based (5G, LTE, WLAN, Bluetooth, satellite) design and test, network simulation, over-the-air testbeds, wireless on FPGAs | Telecom and connected products | Communications, 5G, LTE, WLAN, Bluetooth, Satellite Communications, Wireless Network toolboxes, Wireless Testbench, Wireless HDL |
| RF and mixed-signal | Antennas, RF circuits and PCBs, RF system simulation, mixed-signal (data converters, PLLs), SerDes, signal integrity | Hardware design for high-speed and RF products | Antenna, RF, RF PCB, SerDes, Signal Integrity toolboxes, RF Blockset, Mixed-Signal Blockset |
| Radar and sensor fusion | Radar system design, phased arrays, multi-sensor fusion and tracking | Defense, automotive radar, autonomy | Radar, Phased Array System, Sensor Fusion and Tracking toolboxes |
| Automotive | Engine/ECU calibration, powertrain and vehicle-dynamics reference models, automated-driving algorithms and scenarios, in-vehicle networks (CAN, etc.), AUTOSAR, 3-D road scenes | Largest Model-Based Design market | Model-Based Calibration, Powertrain Blockset, Vehicle Dynamics Blockset, Automated Driving, Vehicle Network, AUTOSAR Blockset, RoadRunner |
| Aerospace | Flight dynamics, environment models, aerospace coordinate systems, UAV design | Aircraft, spacecraft, drones | Aerospace Blockset, Aerospace Toolbox, UAV Toolbox |
| Robotics and autonomy | Manipulators and mobile robots, navigation and SLAM, ROS/ROS 2 integration | Robotics R&D and products | Robotics System, Navigation, ROS toolboxes |
| FPGA, ASIC, and SoC | HDL generation and verification, deep learning on FPGAs, SoC hardware/software partitioning | Hardware acceleration and custom silicon | HDL Coder, HDL Verifier, Deep Learning HDL Toolbox, SoC Blockset |
| Code verification | Static analysis and formal proof for C/C++/Ada | Software quality and certification | Polyspace family |
| Test and measurement | Data acquisition, instrument control, camera acquisition, industrial protocols (OPC UA, Modbus, MQTT), IoT data | Lab automation, connecting to real hardware | Data Acquisition, Instrument Control, Image Acquisition, Industrial Communication toolboxes, ThingSpeak |
| Embedded targets | Microcontroller- and board-specific blocksets with peripheral drivers | Deploying straight to popular hardware | C2000, STM32, Raspberry Pi blocksets |
| Computational finance | Financial modeling, econometrics, risk, instruments, market data feeds, spreadsheet integration | Quantitative finance | Financial, Econometrics, Risk Management, Financial Instruments, Datafeed toolboxes, Spreadsheet Link |
| Computational biology | Sequence and genomics analysis, and pharmacokinetic/systems-biology modeling | Life sciences and pharma | Bioinformatics Toolbox, SimBiology |
| Reporting and databases | Automated document generation from code and models, and database connectivity | Deliverables and enterprise data | MATLAB/Simulink Report Generator, Database Toolbox |
| Teaching and learning | Course authoring, automated grading of code assignments, self-paced online courses | Academic adoption, which feeds the industry talent pipeline | MATLAB Course Designer, MATLAB Grader, online training |
| Online services | Browser-based environments, cloud drive, mobile app | Accessibility and zero install | MATLAB Online, Simulink Online, MATLAB Drive, MATLAB Mobile |

**Why this matters for the core:** the ecosystem is the main lock-in mechanism. A competitor needs (a) an extension model strong enough for third parties and partners to fill these families, and (b) a short list of families to build first-party. See §8 and §9.

---

## 7. Cross-cutting requirements (non-functional)

| ID | Requirement (what) | Why it matters |
|---|---|---|
| NFR-01 | **Determinism and reproducibility, as a ladder (RL-003):** (1) the same simulation re-run on any supported host OS or CPU is bit-identical; (2) a simulation built natively and for wasm32 is bit-identical; (3) a generated payload in SIL and the reference controller are bit-identical per tick when they share math kernels; (4) SIL and PIL of the same payload are bit-identical per tick; (5) everything else (HIL, reduced-precision variants) meets stated tolerances. Random studies and fault injections are reproducible from a recorded algorithm and seed. See the companion's §4.3. | Debugging, regression testing, and certification all depend on knowing exactly which results must match exactly. |
| NFR-02 | **Numerical correctness and documented accuracy:** solver tolerances honored, edge cases (NaN, Inf, overflow) handled predictably, and known limitations published. | Engineering decisions rest on the numbers. |
| NFR-03 | **Performance and scalability:** interactive responsiveness for everyday work, plus scaling to models with hundreds of thousands of blocks and data sets beyond memory. | Industrial models and data are huge. |
| NFR-04 | **Backward compatibility and upgrade path:** older files open and behave the same, and deprecations are announced and migrated automatically where possible. | Programs last 10–30 years. |
| NFR-05 | **Open-standards interoperability:** FMI, SysML v2, ReqIF-style requirements exchange, AUTOSAR, ASAM calibration formats, MISRA, DDS, ROS, Parquet and HDF-class data formats, MCP for AI agents. | Customers resist lock-in and need to fit existing toolchains. Open standards are also the clean-room-safe route to interoperability. |
| NFR-06 | **End-to-end traceability (digital thread):** requirements ↔ architecture ↔ design ↔ code ↔ tests ↔ results, navigable in both directions and reportable. | Regulatory evidence and impact analysis. |
| NFR-07 | **Tool-qualification readiness:** a development process, documentation, and test suites for the product itself that support qualifying it under DO-330 and ISO 26262 / IEC 61508. | Without this, high-integrity customers can't adopt the product. |
| NFR-08 | **Team collaboration:** source-control-friendly artifacts, semantic diff and merge for models and data, parallel development via componentization, and locking or merge for binary artifacts. | Engineering is a team activity. |
| NFR-09 | **IP protection:** protected models, obfuscated code, and access-controlled sharing. | Supply-chain collaboration. |
| NFR-10 | **Security:** safe handling of credentials and secrets, trustworthy add-on distribution, and secure-coding checks for generated code. | Enterprise IT requirements and connected-product security. |
| NFR-11 | **Full automation:** everything doable through the GUI is also doable through scripts or APIs, with headless/batch operation. | CI/CD, large studies, and AI-agent operation. |
| NFR-12 | **Extensibility:** documented, stable APIs for blocks, libraries, apps, file adapters, checks, code-generation customizations, and target support. | Ecosystem growth (§6). |
| NFR-13 | **Platform coverage:** Windows, macOS (including ARM), Linux, and modern browsers, with consistent behavior. | Heterogeneous engineering organizations. |
| NFR-14 | **Accessibility and internationalization:** screen-reader and keyboard access, localized UI and messages. | Legal compliance and global markets. |
| NFR-15 | **AI and agent readiness:** model and code artifacts that machines can read, plus programmatic access designed for AI assistants and external agents. | 2026 market expectation, and the reference vendor is investing heavily here. |
| NFR-16 | **Runtime distribution without authoring licenses:** deployed apps, simulations, and services run without the full environment. | Wider reach of customer-built tools. |
| NFR-17 | **Learnability:** a first-session experience equivalent to §4.1 and §5.1.1, with built-in examples and context help. | Adoption, especially in academia. |
| NFR-18 | **Requirement-to-test traceability for the tool's own development (RL-014):** every specification ID maps through review items (RL-nnn) and implementation requirements (AL-AREA-nn) to at least one named test, with a CI check that fails if any implementation requirement lacks its test. IDs are unique, never reused, and retired IDs stay listed. | Tool-qualification evidence (NFR-07) has to be built from the start, not reconstructed. |

---

## 8. Suggested phasing (for discussion)

These priorities are the analyst's recommendation, not derived from the sources. **For the v1 product, §0.4 supersedes this table.** It remains the long-term suggestion for the full catalog.

| Phase | Theme | Scope (spec IDs) | Exit criterion |
|---|---|---|---|
| **0: Foundations** | Usable numerical environment | LANG-*, DT-01–09/12, PROG-01/02/05, MATH-01/02, DATA-01, GFX-01/03/08, ENV-01/08/11, DEV-01/02 | A new user can complete basic data-analysis and scripting tasks |
| **1: Modeling MVP** | Introductory-course parity for block diagrams and state machines | §4.1, CORE-*, ED-01/02, §4.4 P0 rows, ARCH-01, BEH-01/02, SIG-01/05, SIM-01–03/09/10, EXTB-01, §5.1.1 and SM P0 rows | Equivalents of both introductory course outlines can be completed end to end |
| **2: Professional modeling** | Scale, data, automation | Remaining P1 rows in §3–§5.1; ARCH-02–06, DD-*, SIM-04–08/11/12, INT-01/02, EXTB-02/03, ED-05/07/09, PHY-01/02/04/06/07, DEV-04–10 | A team can build, share, and regression-test a multi-component plant + controller model in CI |
| **3: Production path** | Code generation and verification | CG-01/02/04/05/07/08/13/14, VV-01–07, REQ-01–03, SE-01, RT-01–04/09 | A model goes to qualified-quality embedded C with SIL equivalence and coverage evidence |
| **4: High integrity** | Certification | VV-08–10, CG-03, REQ-04–07, CERT-*, NFR-07 | Tool qualification package for one standard (for example ISO 26262 TCL-3) |
| **5: Ecosystem** | Domain families and partners | §6, selected P3 rows | Partner SDK published, with first-party families chosen by market analysis |

---

## 9. Open decisions for the team

These choices shape everything above and need explicit decisions, some with counsel. They are listed, not answered.

1. **Language compatibility level.** Should the new product run existing algorithm-language source code (high migration value, larger legal and engineering surface), offer a similar-but-different language, or use an established open language (for example Python, Julia, or Rust-based DSLs) as the scripting layer?
2. **Model and data file compatibility.** *Decided for v1 (RL-008):* the new product's canonical format is its own versioned text format (ED-12). Importing the reference product's model and data files is a non-goal for v1. If it is ever pursued, it needs its own legal review and clean-room workstream. Open exchange formats (FMI, SysML v2, ReqIF, HDF5/Parquet) remain the lower-risk route to interoperability.
3. **First-party vs. partner ecosystem.** Which §6 families to build first-party, and which to leave to partners.
4. **Certification targets and order.** Which standard and qualification level to pursue first, since this drives process requirements from day one (NFR-07).
5. **Real-time hardware strategy.** *Decided for v1:* the middleware device platform (boards running signed WASM payloads, programmed from the browser) is the deployment and HIL target. See the companion's §7.
6. **Deployment model.** Desktop-first, browser-first, or both. This decision affects the architecture of every editor.
7. **AI strategy.** A built-in assistant, an agent-first open protocol (MCP), or both (§3.12).
8. **Naming and trade dress.** Product, block, and function names must not use the reference vendor's trademarks (§0.2).
9. **Licensing and runtime distribution model** (NFR-16).

---

## 10. Sources (provenance record)

All sources were accessed on 2026-11-30 from public pages, except where noted. Documentation pages are for release R2026b.

| ID | Source | URL |
|---|---|---|
| S1 | MATLAB documentation home | https://www.mathworks.com/help/matlab/index.html |
| S2 | MATLAB product page | https://www.mathworks.com/products/matlab.html |
| S3 | MATLAB: Language Fundamentals | https://www.mathworks.com/help/matlab/language-fundamentals.html |
| S4 | MATLAB: Data Types | https://www.mathworks.com/help/matlab/data-types.html |
| S5 | MATLAB: Data Import and Analysis | https://www.mathworks.com/help/matlab/data-import-and-analysis.html |
| S6 | MATLAB: Large Files and Big Data | https://www.mathworks.com/help/matlab/large-files-and-big-data.html |
| S7 | MATLAB: Mathematics | https://www.mathworks.com/help/matlab/mathematics.html |
| S8 | MATLAB: Graphics | https://www.mathworks.com/help/matlab/graphics.html |
| S9 | MATLAB: Programming | https://www.mathworks.com/help/matlab/programming-and-data-types.html |
| S10 | MATLAB: App Building | https://www.mathworks.com/help/matlab/gui-development.html |
| S11 | MATLAB: Software Development | https://www.mathworks.com/help/matlab/software-development.html |
| S12 | MATLAB: External Language Interfaces | https://www.mathworks.com/help/matlab/external-language-interfaces.html |
| S13 | MATLAB: Environment and Settings | https://www.mathworks.com/help/matlab/desktop-tools-and-development-environment.html |
| S14 | Simulink documentation home | https://www.mathworks.com/help/simulink/index.html |
| S15 | Simulink product page | https://www.mathworks.com/products/simulink.html |
| S16 | Simulink: Environment Fundamentals | https://www.mathworks.com/help/simulink/simulink-environment.html |
| S17 | Simulink: Concepts | https://www.mathworks.com/help/simulink/simulink-concepts.html |
| S18 | Simulink: Block Libraries | https://www.mathworks.com/help/simulink/block-libraries.html |
| S19 | Simulink: Modeling | https://www.mathworks.com/help/simulink/modeling.html |
| S20 | Simulink: Design Model Architecture | https://www.mathworks.com/help/simulink/design-model-architecture.html |
| S21 | Simulink: Manage Design Data | https://www.mathworks.com/help/simulink/manage-design-data.html |
| S22 | Simulink: Design Model Behavior | https://www.mathworks.com/help/simulink/design-models.html |
| S23 | Simulink: Configure Signals, States, and Parameters | https://www.mathworks.com/help/simulink/configure-signals-states-and-parameters.html |
| S24 | Simulink: Simulation | https://www.mathworks.com/help/simulink/simulation.html |
| S25 | Simulink: Simulation Integration | https://www.mathworks.com/help/simulink/simulation-integration.html |
| S26 | Simulink: Block and Blockset Authoring | https://www.mathworks.com/help/simulink/blockset-authoring.html |
| S27 | Stateflow documentation home | https://www.mathworks.com/help/stateflow/index.html |
| S28 | Simscape documentation home | https://www.mathworks.com/help/simscape/index.html |
| S29 | Simulink Coder documentation home | https://www.mathworks.com/help/rtw/index.html |
| S30 | Embedded Coder documentation home | https://www.mathworks.com/help/ecoder/index.html |
| S31 | MATLAB Coder documentation home | https://www.mathworks.com/help/coder/index.html |
| S32 | HDL Coder documentation home | https://www.mathworks.com/help/hdlcoder/index.html |
| S33 | Simulink Test documentation home | https://www.mathworks.com/help/sltest/index.html |
| S34 | Simulink Design Verifier documentation home | https://www.mathworks.com/help/sldv/index.html |
| S35 | Simulink Coverage documentation home | https://www.mathworks.com/help/slcoverage/index.html |
| S36 | Simulink Check documentation home | https://www.mathworks.com/help/slcheck/index.html |
| S37 | Requirements Toolbox documentation home | https://www.mathworks.com/help/slrequirements/index.html |
| S38 | System Composer documentation home | https://www.mathworks.com/help/systemcomposer/index.html |
| S39 | Simulink Real-Time documentation home | https://www.mathworks.com/help/slrealtime/index.html |
| S40 | Simulink Control Design documentation home | https://www.mathworks.com/help/slcontrol/index.html |
| S41 | MathWorks product catalog | https://www.mathworks.com/products.html |
| S42 | Simulink Onramp course page: module and lesson titles only. Module titles are visible without signing in. Lesson titles were viewed while signed in to a user account. The course was not started. | https://matlabacademy.mathworks.com/details/simulink-onramp/simulink |
| S43 | Stateflow Onramp course page: module and lesson titles only, under the same conditions as S42 | https://matlabacademy.mathworks.com/details/stateflow-onramp/stateflow |
| S44 | MATLAB MCP Core Server: public repository and MathWorks product/blog pages (via web search) | https://github.com/matlab/matlab-mcp-core-server |

**Not consulted:** reference-product source code, binaries, file formats, licensed software sessions, course lesson content and exercises, and support or bug-report databases beyond noting that one exists (CG-14).

---

## 11. Change log

**v0.2 (2026-11-30).** Applies the product team's redline review (RL-001 to RL-019). The full dispositions are in the companion `robot-simulation-use-case.md` §9. No new reference-product material was consulted for these changes: they come from the review and the account owner's own repositories.

| Change | Driven by |
|---|---|
| Added §0.4, product scope for v1, and noted that it supersedes §8 for v1 | RL-018 |
| SIM-01 narrowed to fixed-step solvers (P0); variable-step and implicit solvers moved to the new SIM-15 (P2) | RL-005 |
| SIM-09 gained a decimation policy | RL-004 |
| NFR-01 rewritten as a determinism ladder | RL-003 |
| Added CG-16, WASM payload generation (P1, in v1) | RL-006 |
| Added ED-12, the canonical model format (P0); §9 decision 2 decided | RL-008 |
| Added SIG-09, the identifier contract (P0) | RL-010 |
| Added ARCH-08 and ED-11, proposed in the companion's §5 and now accepted | Companion §5, RL-010 |
| Added NFR-18, requirement-to-test traceability | RL-014 |
| §9 decision 5 decided (middleware platform) | Companion §7 |
| §0.1 clarified: the out-of-scope file formats are the reference product's | RL-008 |

**v0.1 (2026-11-30).** First draft.

---

*End of document.*

