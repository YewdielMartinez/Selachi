<#
.SYNOPSIS
    Prints canned developer-tool output (no colours of its own) to see the smart tint.

.DESCRIPTION
    Run it inside Selachi (or point a [[profiles]] entry at it, see bench/tint-shots.ps1). Every line is
    plain text, except the last block, which sets ANSI colours itself so you can check that the tint never
    overrides them. Nothing here touches the network or the disk.
#>
$ESC = [char]27
function Out-Plain([string[]]$lines) { foreach ($l in $lines) { [Console]::Out.WriteLine($l) } }

Out-Plain @(
    '$ cargo build',
    '   Compiling selachi v0.1.0 (C:\work\selachi)',
    'warning: unused variable: `x`',
    '  --> crates/app/src/terminal_view.rs:420:13',
    'error[E0308]: mismatched types',
    '  --> crates/app/src/terminal_element.rs:88:9',
    'error: could not compile `selachi` (bin "selachi") due to 1 previous error',
    '',
    '$ php artisan migrate',
    '   INFO  Running migrations.',
    '  2024_01_01_000000_create_users_table ........................ 12ms DONE',
    '  2024_01_02_000000_create_posts_table ........................ 3ms FAIL',
    '',
    '$ vendor/bin/phpunit',
    'PHPUnit 11.0.3 by Sebastian Bergmann and contributors.',
    'Time: 00:00.123, Memory: 8.00 MB',
    'There was 1 failure:',
    '1) Tests\Unit\ExampleTest::test_it_adds',
    'Failed asserting that 3 matches expected 4.',
    '#0 /var/www/app/tests/Unit/ExampleTest.php(14): PHPUnit\Framework\Assert::assertSame()',
    'FAILURES!',
    'Tests: 5, Assertions: 7, Failures: 1.',
    '',
    '$ pnpm test',
    ' WARN  deprecated rimraf@3.0.2: Rimraf versions prior to v4 are no longer supported',
    ' ✓ src/format.test.ts (3 tests) 5ms',
    ' ❯ src/api.test.ts (2 tests | 1 failed) 31ms',
    ' Test Files  1 failed | 1 passed (2)',
    '      Tests  1 failed | 4 passed (5)',
    '    at Object.<anonymous> (/app/src/api.test.ts:21:11)',
    'npm ERR! code ELIFECYCLE',
    'src/app.ts(12,5): error TS2322: Type string is not assignable to type number.',
    '',
    '$ git status',
    'Changes not staged for commit:',
    "`tmodified:   src/main.rs",
    "`tdeleted:    old.txt",
    ' M src/lib.rs',
    '?? notes.md',
    '@@ -10,4 +10,5 @@ fn main() {',
    '+    println!("hello");',
    '-    println!("bye");',
    '',
    '[2026-12-03 10:21:44] local.ERROR: Connection refused (SQL: select 1)',
    'GET /api/users 200 12ms',
    'POST /login 422 4ms',
    'GET /boom 500 90ms',
    '  Local:   http://localhost:5173/',
    ''
)
# Coloured by the program itself: the tint must leave these alone.
[Console]::Out.WriteLine("$ESC[31merror: this line is red on purpose$ESC[0m (set by the program)")
[Console]::Out.WriteLine("$ESC[32mPASS$ESC[0m  tests/Unit/ExampleTest.php  $ESC[90m12ms$ESC[0m")
