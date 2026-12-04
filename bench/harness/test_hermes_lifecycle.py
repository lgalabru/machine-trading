"""Exercise the installed adapter hooks, rather than only helper functions."""
import sys
import unittest
from pathlib import Path
from unittest.mock import AsyncMock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mtx_hermes import Hermes, HarborHermes


class LifecycleTests(unittest.IsolatedAsyncioTestCase):
    def agent(self):
        agent = Hermes.__new__(Hermes)
        agent._resume = False
        agent.exec_as_agent = AsyncMock()
        agent._inventory = AsyncMock(return_value='')
        return agent

    async def test_fresh_run_checks_isolation_and_always_records_final_inventory(self):
        agent = self.agent()
        environment, context = object(), object()
        with patch.object(HarborHermes, 'run', new_callable=AsyncMock) as run:
            run.side_effect = TimeoutError('synthetic deadline')
            with self.assertRaises(TimeoutError):
                await agent.run('synthetic instruction', environment, context)
            run.assert_awaited_once_with('synthetic instruction', environment, context)
        self.assertEqual([call.args[1] for call in agent._inventory.await_args_list], ['start', 'end'])
        self.assertIn('state.db-wal', agent.exec_as_agent.await_args.kwargs['command'])

    async def test_contaminated_home_never_starts_model(self):
        agent = self.agent()
        agent._inventory.return_value = '/tmp/hermes/skills/unexpected'
        with patch.object(HarborHermes, 'run', new_callable=AsyncMock) as run:
            with self.assertRaisesRegex(RuntimeError, 'memories or skills'):
                await agent.run('synthetic instruction', object(), object())
            run.assert_not_awaited()

    def test_hooks_are_defined_on_adapter(self):
        self.assertIn('run', Hermes.__dict__)
        self.assertIn('_inventory', Hermes.__dict__)


if __name__ == '__main__':
    unittest.main()
