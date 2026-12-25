using System;
using System.IO;

class C
{
    static void Main()
    {
        using (var stream = new MemoryStream())
        {
            _ = new Action(
                    () => { }
                );
        }
    }
}