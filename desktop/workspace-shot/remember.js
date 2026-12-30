// Adds a finished recording to the recently used files, for run-recorder.sh.
//   gjs -m remember.js <file>
import Gio from 'gi://Gio';
import { rememberFiles } from '../workspace-theme/recent.js';

await rememberFiles([Gio.File.new_for_path(ARGV[0]).get_uri()], 'workspace-shot');
