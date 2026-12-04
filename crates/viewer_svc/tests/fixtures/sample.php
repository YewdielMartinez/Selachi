<?php
declare(strict_types=1);

namespace App\Http\Controllers;

use App\Models\User;
use Illuminate\Http\Request;

#[Route('/users', name: 'users')]
final class UserController extends Controller implements Countable
{
    private const LIMIT = 10;

    public function __construct(private readonly UserRepository $repo) {}

    public function show(Request $request, int $id): string
    {
        $user = User::find($id);
        $sql = <<<SQL
            SELECT id, name FROM users WHERE id = 1
            SQL;
        $raw = <<<'EOT'
            literal $text
            EOT;
        return "Hello {$user->name}\n";
    }
}
?>
<!DOCTYPE html>
<html>
<head>
  <style>body { color: red; }</style>
  <script>const answer = 42;</script>
</head>
<body class="home">
  <?php foreach ($items as $item): ?>
    <li><?= htmlspecialchars($item) ?></li>
  <?php endforeach; ?>
</body>
</html>
