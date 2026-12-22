"""Regression checks for the pilot study. No game files or Steam access."""
import unittest
from pilot_study import grid, visual, encounters, iou, predict, relatives

class Pilot(unittest.TestCase):
    def test_clipped_regions(self):
        for i in range(9):
            x,y=i%3*95,i//3*50
            self.assertEqual(grid([x,y,x+10,y+10],200,110),i)
        with self.assertRaises(ValueError):
            grid([0,0,0,20],100,100)

    def test_visual_identity(self):
        self.assertEqual(visual("base_sentry_sapphire"),"base_sentry")
        self.assertEqual(visual("walker_amber"),"walker")
        self.assertEqual(visual("guardian_amber"),"guardian_amber")
        self.assertEqual(visual("summon_rat_sapphire"),"rat")

    def test_combat_pair(self):
        shot=dict(team=4,hero=dict(id=1,serial=5),unit=dict(id=2,serial=6),
                  tick=100,net=150,hero_attacks=True,bullet=True)
        shot['class']='neutral_plant'
        reply=dict(shot,tick=130,net=180,hero_attacks=False,bullet=False)
        self.assertEqual(len(list(encounters([(7,shot),(7,reply),(7,reply)]))),1)
        for override in [dict(tick=229,net=279),dict(net=182),dict(hero_attacks=True),
                         dict(unit=dict(id=2,serial=7)),dict(hero=dict(id=1,serial=6))]:
            self.assertFalse(list(encounters([(7,shot),(7,dict(reply,**override))])))
        self.assertFalse(list(encounters([(7,shot),(8,reply)])))
        self.assertFalse(list(encounters([(7,dict(shot,bullet=False)),(7,reply)])))

    def test_template(self):
        p=dict(x=10,y=10,depth_m=5)
        template=relatives(p,[0,0,20,20])
        self.assertEqual(predict(p,template,100,100),[0,0,20,20])
        self.assertEqual(predict(dict(p,depth_m=10),template,100,100),[5,5,15,15])
        self.assertEqual(iou([0,0,20,20],[5,5,15,15]),0.25)

if __name__=="__main__":
    unittest.main()
