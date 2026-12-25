import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from PIL import Image

from iconize import core, studio


def app(key):
    return core.DesktopApp(key, key.replace('.', ' '), key, '', key)


class StudioTest(unittest.TestCase):
    def setUp(self):
        self.apps = [app(k) for k in ('A', 'B', 'C', 'Dotify', 'fun.dotify.Beta', 'D', 'E', 'F', 'G')]

    def test_pins_preserve_order_and_selected_identity(self):
        pins = ['C.desktop', 'fun.dotify.beta', 'B', 'C', 'unknown']
        group = studio.neighbours(self.apps, self.apps[4], pins=pins)
        self.assertEqual([x.app_id for x in group], ['C', 'fun.dotify.Beta', 'B'])
        group = studio.neighbours(self.apps, self.apps[0], pins=pins)
        self.assertEqual([x.app_id for x in group], ['C', 'fun.dotify.Beta', 'A', 'B'])

    def test_manual_selection_and_defaults(self):
        self.assertEqual(studio.neighbours(self.apps, self.apps[4], chosen=set()), [self.apps[4]])
        self.assertEqual(len(studio.neighbours(self.apps, self.apps[7])), 7)
        self.assertIn(self.apps[7], studio.neighbours(self.apps, self.apps[7]))
        self.assertEqual(studio.neighbours(self.apps, self.apps[1], chosen={'A', 'B'}, pins=['C']), self.apps[:2])

    def test_reads_pins_safely(self):
        with TemporaryDirectory() as tmp, patch.dict('os.environ', XDG_CONFIG_HOME=tmp):
            path = Path(tmp)/'ryoku/shell.json'
            path.parent.mkdir()
            for data in ('{', '[]', '{"dock":null}', '{"dock":{"pinned":"zen"}}'):
                path.write_text(data)
                self.assertEqual(studio.pins(), [])
            path.write_text(json.dumps({'dock':{'pinned':['zen',None,'steam']}}))
            self.assertEqual(studio.pins(), ['zen','steam'])

    def test_export_uses_selected_palette_and_zoom_preserving_alpha(self):
        src = Image.new('RGBA', (16,16), '#ff0000')
        data = studio.render_png(src, 1, dict(colors=['#000000','#FFFFFF'], discrete=True))
        from io import BytesIO
        im = Image.open(BytesIO(data))
        self.assertEqual(im.size,(1024,1024))
        self.assertEqual(im.getpixel((512,512)),(0,0,0,255))
        self.assertEqual(im.getpixel((1,1))[3],0)
        im = Image.open(BytesIO(studio.render_png(src,2,None)))
        self.assertEqual(im.getpixel((1,1)),(255,0,0,255))
        self.assertEqual(src.getpixel((1,1)),(255,0,0,255))

    def test_filter_by_tokens_or_id(self):
        self.assertTrue(studio.matches(self.apps[4], 'dotify beta'))
        self.assertTrue(studio.matches(self.apps[4], 'FUN.DOTIFY'))
        self.assertFalse(studio.matches(self.apps[3], 'dotify beta'))

    def test_collection_choices_match_exact_app_and_deduplicate_art(self):
        pack = {'entries': [
            dict(app_id='Dotify', image='stable', scale=1),
            dict(app_id='fun.dotify.Beta', image='beta', scale=1.5),
            dict(app_id='FUN.DOTIFY.BETA', image='beta', scale=1.5),
        ]}
        with patch('iconize.library.read', return_value={'Test': pack}), \
             patch('iconize.library.entry_image', side_effect=lambda e: e['image']):
            self.assertEqual(studio.variants('fun.dotify.Beta'), [('Test','beta',1.5)])
