using System;

class Test
{
    void M()
    {
        int x = 1, y = 2;
        Func<int> a = () => x,
                  b = () => y;
    }
}