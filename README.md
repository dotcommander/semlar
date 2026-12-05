<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

Semlar searches your code and serves embeddings on your machine.

<a id="install-semlar"></a>
<a id="install-and-ask-your-first-question"></a>

Install on an Apple Silicon Mac.

```sh
brew install dotcommander/tap/semlar
```

[Other ways to install](docs/setup.md#install-a-release-archive)

<a id="search-a-whole-project"></a>

## Explore your code

Open a project and ask a question.

```sh
semlar ask 'When do retries stop?'
```

You get the matching code, file name, and line numbers. This works offline.

<a id="get-embeddings-for-an-app"></a>

## Get embeddings for your app

Building a notes app? Use embeddings to find notes with similar meanings. Start the local API.

```sh
semlar model install
semlar serve --preload
```

Send two notes from another terminal.

```sh
curl -fsS http://127.0.0.1:8000/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["Forgot my password","Recover my account"]}'
```

You get one vector per note, ready to compare.

[Code search guide](docs/commands.md) · [API guide](docs/http.md)

## When to use Semlar

**For code.** If you know the function name, use your editor’s search. If you only know what the code does, ask Semlar. You can give the matching lines to a coding agent.

**For embeddings.** A hosted API runs the model for you. With Semlar, your text stays on your machine and you pay no fee per request. In a test on an M2 Max, Semlar’s default model took 0.18 ms per short passage (warm median, packed output). It found the right passage first for 21 of 24 questions about our docs. BGE Small found it first for 23. [Benchmark details](BENCHMARK.md#fast-embeddings-for-local-apps)

## Contribute

[Contributor test setup](CONTRIBUTING.md) · [Report a security vulnerability](SECURITY.md)
